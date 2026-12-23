//! TexMod2 desktop GUI (slint).
//!
//! Declarative UI in `ui/app.slint`; this file is the logic bridge. It reuses
//! `texmod-host` (server, delivery, injector, portable data dir) and
//! `texmod-core` (packages, TPF, definitions, build projects).

// Release builds are a desktop app: Windows must not open a console window
// behind the GUI. Debug builds and tests keep it so logs stay visible.
#![cfg_attr(
    all(windows, not(debug_assertions), not(test), feature = "gui"),
    windows_subsystem = "windows"
)]

#[cfg(not(feature = "gui"))]
fn main() {
    eprintln!(
        "texmod2-gui was built without the `gui` feature.\n\
         Rebuild with: cargo build -p texmod-gui --features gui"
    );
}

#[cfg(feature = "gui")]
fn main() -> Result<(), slint::PlatformError> {
    app::run()
}

#[cfg(feature = "gui")]
mod app {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Mutex;
    use std::time::Duration;

    use serde::{Deserialize, Serialize};
    use slint::{ComponentHandle, ModelRc, VecModel};

    use texmod_core::convert::{self, DdsOptions};
    use texmod_core::def::{self, DefEntry};
    use texmod_core::package::Package;
    use texmod_core::protocol::ServerMessage;
    use texmod_core::texture::DdsCodec;
    use texmod_core::{project, tpf};

    slint::include_modules!();

    // ---------------------------------------------------------------------------
    // Config
    // ---------------------------------------------------------------------------

    #[derive(Default, Clone, Serialize, Deserialize)]
    struct PackageCfg {
        path: String,
        enabled: bool,
    }

    #[derive(Clone, Serialize, Deserialize)]
    struct GameCfg {
        #[serde(default)]
        packages: Vec<PackageCfg>,
        #[serde(default)]
        launch_args: String,
        #[serde(default)]
        dx9_args: bool,
        #[serde(default)]
        launch_via_steam: bool,
        #[serde(default = "default_delivery")]
        delivery: String,
        #[serde(default)]
        asi_override: bool,
        #[serde(default)]
        installed: bool,
        #[serde(default)]
        out_dir: String,
        #[serde(default)]
        launcher_exe: String,
    }

    impl Default for GameCfg {
        fn default() -> Self {
            Self {
                packages: Vec::new(),
                launch_args: String::new(),
                dx9_args: false,
                launch_via_steam: false,
                delivery: default_delivery(),
                asi_override: false,
                installed: false,
                out_dir: String::new(),
                launcher_exe: String::new(),
            }
        }
    }

    /// A game the user added to their library (persisted by executable path).
    #[derive(Default, Clone, Serialize, Deserialize)]
    struct LibraryEntry {
        exe: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        app_id: Option<u32>,
        /// `"steam"` for games picked from the Steam library, else `"local"`.
        #[serde(default)]
        source: String,
        /// Unix seconds of the last Play, 0 when never played.
        #[serde(default)]
        last_played: u64,
    }

    #[derive(Serialize, Deserialize)]
    struct Config {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        packages: Vec<PackageCfg>,
        #[serde(default)]
        games: BTreeMap<String, GameCfg>,
        #[serde(default)]
        library: Vec<LibraryEntry>,
        game_exe: String,
        proxy_path: String,
        out_dir: String,
        format: String,
        save_all: bool,
        #[serde(default)]
        cache_all: bool,
        filter_drawn: bool,
        #[serde(default)]
        settings_rev: u32,
        #[serde(default)]
        opacity: u32,
        replace_overlay: bool,
        log_key: u32,
        #[serde(default = "default_overlay_key")]
        overlay_key: u32,
        #[serde(default = "default_prev_key")]
        prev_key: u32,
        #[serde(default = "default_next_key")]
        next_key: u32,
        #[serde(default = "default_reload_key")]
        reload_key: u32,
        #[serde(default = "default_true")]
        highlight: bool,
        test_pattern: bool,
        #[serde(default = "default_delivery")]
        delivery: String,
        #[serde(default)]
        asi_override: bool,
        #[serde(default)]
        last_used: String,
        /// User-written launch options, appended to the game command line.
        #[serde(default)]
        launch_args: String,
        /// Add `-dx9 -directx9 -d3d9` (ask the game for its DX9 renderer).
        #[serde(default)]
        dx9_args: bool,
        /// Let Steam start the game (`steam.exe -applaunch <id>`) instead of
        /// starting the executable directly.
        #[serde(default)]
        launch_via_steam: bool,
        /// Optional launcher exe: launch it, then inject into the real game
        /// process once it appears.
        #[serde(default)]
        launcher_exe: String,
        /// Legacy migration marker: delivery is stored per game now.
        #[serde(default)]
        delivery_per_game: bool,
        /// Legacy migration marker: launch options are stored per game now.
        #[serde(default)]
        launch_options_per_game: bool,
        /// Build-time conversion of PNG/JPEG/BMP/TGA sources to DDS.
        #[serde(default)]
        build_compress: bool,
        #[serde(default = "default_true")]
        build_mipmaps: bool,
        /// Textures-tab filters (persisted so a session resumes where it was).
        #[serde(default)]
        tex_min_size: u32,
        #[serde(default)]
        tex_format: String,
        #[serde(default)]
        tex_sort: i32,
    }

    fn default_delivery() -> String {
        "auto".into()
    }
    fn default_overlay_key() -> u32 {
        texmod_core::protocol::DEFAULT_OVERLAY_KEY
    }
    fn default_prev_key() -> u32 {
        texmod_core::protocol::DEFAULT_PREV_KEY
    }
    fn default_next_key() -> u32 {
        texmod_core::protocol::DEFAULT_NEXT_KEY
    }
    fn default_reload_key() -> u32 {
        texmod_core::protocol::DEFAULT_RELOAD_KEY
    }
    fn default_true() -> bool {
        true
    }

    impl Default for Config {
        fn default() -> Self {
            Self {
                packages: Vec::new(),
                games: BTreeMap::new(),
                library: Vec::new(),
                game_exe: String::new(),
                proxy_path: String::new(),
                out_dir: String::new(),
                format: "dds".into(),
                save_all: false,
                cache_all: false,
                filter_drawn: false,
                settings_rev: 0,
                opacity: 100,
                replace_overlay: false,
                log_key: 0,
                overlay_key: texmod_core::protocol::DEFAULT_OVERLAY_KEY,
                prev_key: texmod_core::protocol::DEFAULT_PREV_KEY,
                next_key: texmod_core::protocol::DEFAULT_NEXT_KEY,
                reload_key: texmod_core::protocol::DEFAULT_RELOAD_KEY,
                highlight: true,
                test_pattern: false,
                delivery: "auto".into(),
                asi_override: false,
                last_used: String::new(),
                launch_args: String::new(),
                dx9_args: false,
                launch_via_steam: false,
                launcher_exe: String::new(),
                delivery_per_game: false,
                launch_options_per_game: false,
                build_compress: false,
                build_mipmaps: true,
                tex_min_size: 0,
                tex_format: String::new(),
                tex_sort: 0,
            }
        }
    }

    fn config_path() -> PathBuf {
        texmod_host::data_dir().join("texmod2.json")
    }

    fn load_config() -> Config {
        let path = config_path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str(&text) {
                return cfg;
            }
        }
        // One-time read of the legacy next-to-exe config; save into the new
        // state directory so the old folder is never used for writes again.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let legacy = dir.join("texmod2.json");
                if let Ok(text) = std::fs::read_to_string(&legacy) {
                    if let Ok(cfg) = serde_json::from_str::<Config>(&text) {
                        save_config(&cfg);
                        return cfg;
                    }
                }
            }
        }
        Config::default()
    }

    fn save_config(cfg: &Config) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(cfg) {
            let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
            if std::fs::write(&tmp, s).is_ok() && std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Helpers
    // ---------------------------------------------------------------------------

    // ---------------------------------------------------------------------------
    // Launch options
    // ---------------------------------------------------------------------------

    /// The usual switches a game recognises as "use the Direct3D 9 renderer".
    const DX9_LAUNCH_ARGS: [&str; 3] = ["-dx9", "-directx9", "-d3d9"];

    /// Split a user-written command line into arguments; quotes group words.
    fn split_args(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        for c in s.chars() {
            match quote {
                Some(q) => {
                    if c == q {
                        quote = None;
                    } else {
                        cur.push(c);
                    }
                }
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                None => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    /// Build the final command line: the user's options, then the DX9 switches
    /// when requested (never duplicated, case-insensitive).
    fn build_args(user: &str, dx9: bool) -> Vec<String> {
        let mut args = split_args(user);
        if dx9 {
            for a in DX9_LAUNCH_ARGS {
                if !args.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                    args.push(a.to_string());
                }
            }
        }
        args
    }

    fn cache_dir_for_game(exe: &str) -> PathBuf {
        let key = game_key_of(exe);
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in key.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
        texmod_host::data_dir()
            .join("orig-cache")
            .join(format!("{h:016X}"))
    }

    fn cache_path_for_game(exe: &str, hash: u32) -> PathBuf {
        cache_dir_for_game(exe).join(format!("0x{hash:08X}.dds"))
    }

    fn game_key_of(exe: &str) -> String {
        if exe.is_empty() {
            return String::new();
        }
        let p = Path::new(exe);
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let folder = p
            .parent()
            .and_then(|d| d.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if folder.is_empty() {
            name
        } else {
            format!("{folder}/{name}")
        }
    }

    fn file_name(p: &Path) -> String {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("?")
            .to_string()
    }

    // --- game library helpers ------------------------------------------------

    /// Readable path form for storage/display (Windows prefers backslashes).
    #[cfg(windows)]
    fn normalize_exe(p: &str) -> String {
        p.replace('/', "\\")
    }
    #[cfg(not(windows))]
    fn normalize_exe(p: &str) -> String {
        p.replace('\\', "/")
    }

    fn open_folder(dir: &Path) {
        #[cfg(windows)]
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
        #[cfg(not(windows))]
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }

    /// Comparison key for executable paths (case- and separator-insensitive).
    fn exe_key(p: &str) -> String {
        normalize_exe(p).to_ascii_lowercase()
    }

    /// The name saved with the entry, or a readable file stem as a fallback.
    fn display_name(entry: &LibraryEntry) -> String {
        if !entry.name.trim().is_empty() {
            return entry.name.clone();
        }
        exe_stem(&entry.exe)
    }

    fn exe_stem(exe: &str) -> String {
        Path::new(exe)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.replace(['_', '.'], " ").trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Unknown game".into())
    }

    fn entry_subtitle(entry: &LibraryEntry) -> String {
        let mut parts = Vec::new();
        if !Path::new(&entry.exe).is_file() {
            parts.push("missing".to_string());
        }
        match entry.source.as_str() {
            "steam" => parts.push("Steam".into()),
            _ => parts.push("Local".into()),
        }
        parts.join(" · ")
    }

    fn initial_of(name: &str) -> String {
        name.chars()
            .find(|c| c.is_alphanumeric())
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".into())
    }

    /// A muted colour derived from the name, for the letter tile.
    fn tint_of(name: &str) -> slint::Color {
        const TINTS: [(u8, u8, u8); 8] = [
            (59, 74, 107),
            (74, 59, 95),
            (58, 88, 72),
            (95, 74, 59),
            (59, 85, 96),
            (85, 64, 90),
            (68, 80, 59),
            (74, 59, 69),
        ];
        let hash = name.bytes().fold(2_166_136_261u32, |h, b| {
            (h ^ b as u32).wrapping_mul(16_777_619)
        });
        let (r, g, b) = TINTS[hash as usize % TINTS.len()];
        slint::Color::from_rgb_u8(r, g, b)
    }

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Load an image from disk for the UI (Steam capsule art is JPEG or PNG).
    fn load_image(path: &Path) -> Option<slint::Image> {
        let bytes = std::fs::read(path).ok()?;
        let decoded = image::load_from_memory(&bytes).ok()?.to_rgba8();
        rgba_image(decoded.as_raw(), decoded.width(), decoded.height())
    }

    fn file_stem_of(rel: &str) -> String {
        Path::new(rel)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string()
    }

    fn ext_of(rel: &str) -> String {
        Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
    }

    fn human_size(n: u64) -> String {
        if n < 1024 {
            format!("{n} B")
        } else if n < 1024 * 1024 {
            format!("{:.1} KB", n as f64 / 1024.0)
        } else {
            format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
        }
    }

    /// UTC `HH:MM:SS` for a capture timestamp (no date/timezone dependency).
    fn fmt_time(secs: u64) -> String {
        let s = secs % 86_400;
        format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    }

    fn resolve_rel(dir: &Path, rel: &str) -> PathBuf {
        let p = Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        }
    }

    fn vk_name(vk: u32) -> String {
        match vk {
            0 => "None".into(),
            0x08 => "Backspace".into(),
            0x09 => "Tab".into(),
            0x0D => "Enter".into(),
            0x1B => "Esc".into(),
            0x20 => "Space".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0x60..=0x69 => format!("Numpad {}", vk - 0x60),
            0x6A => "Numpad *".into(),
            0x6B => "Numpad +".into(),
            0x6D => "Numpad -".into(),
            0x6E => "Numpad .".into(),
            0x6F => "Numpad /".into(),
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            0x30..=0x39 => ((b'0' + (vk - 0x30) as u8) as char).to_string(),
            0x41..=0x5A => ((b'A' + (vk - 0x41) as u8) as char).to_string(),
            0xBA => ";".into(),
            0xBB => "=".into(),
            0xBC => ",".into(),
            0xBD => "-".into(),
            0xBE => ".".into(),
            0xBF => "/".into(),
            0xC0 => "`".into(),
            0xDB => "[".into(),
            0xDC => "\\".into(),
            0xDD => "]".into(),
            0xDE => "'".into(),
            _ => format!("Key 0x{vk:02X}"),
        }
    }

    /// Map a typed character to a Windows virtual-key code (best effort for the
    /// slint key capture, which only exposes text).
    fn char_to_vk(text: &str) -> Option<u32> {
        let c = text.chars().next()?;
        Some(match c {
            '0'..='9' => 0x30 + (c as u32 - '0' as u32),
            'a'..='z' => 0x41 + (c as u32 - 'a' as u32),
            'A'..='Z' => 0x41 + (c as u32 - 'A' as u32),
            ' ' => 0x20,
            '-' => 0xBD,
            '=' => 0xBB,
            ',' => 0xBC,
            '.' => 0xBE,
            '/' => 0xBF,
            '`' => 0xC0,
            '[' => 0xDB,
            '\\' => 0xDC,
            ']' => 0xDD,
            ';' => 0xBA,
            _ => return None,
        })
    }

    fn contains_marker(path: &Path) -> bool {
        texmod_host::delivery::is_texmod_proxy(path)
    }

    /// Default export folder for a game: `<game dir>/texmod2_out`.
    fn default_out_dir_for_exe(exe: &str) -> String {
        Path::new(exe)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join("texmod2_out").display().to_string())
            .unwrap_or_default()
    }

    /// True when the file's PE bitness matches `bitness` (the proxy must match
    /// the game: a 32-bit game cannot load the 64-bit DLL and vice versa).
    fn dll_matches(path: &Path, bitness: texmod_host::Bitness) -> bool {
        texmod_host::pe::bitness(path) == bitness
    }

    /// Encode built package bytes for the chosen output extension (`.tpf` or
    /// uMod-compatible `.zip`).
    fn output_package_bytes(tpf_bytes: Vec<u8>, out: &str) -> Result<Vec<u8>, String> {
        let ext = Path::new(out)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("tpf")
            .to_ascii_lowercase();
        match ext.as_str() {
            "zip" => Package::from_tpf_bytes(&tpf_bytes)
                .map_err(|e| e.to_string())?
                .to_zip()
                .map_err(|e| e.to_string()),
            _ => Ok(tpf_bytes),
        }
    }

    fn read_package(path: &Path, enabled: bool) -> Result<LoadedPackage, String> {
        let info = Package::inspect_path(path).map_err(|e| e.to_string())?;
        if info.mappings.is_empty() {
            return Err(
                "no replacement textures found (need a texmod.def or NAME_0xHASH.ext)".into(),
            );
        }
        let kind = match info.kind {
            texmod_core::package::PackageKind::Tpf => "TPF",
            texmod_core::package::PackageKind::Zip => "ZIP",
            texmod_core::package::PackageKind::Texture => "texture",
        };
        let mut comment = info.comment.clone();
        if !info.missing.is_empty() {
            let note = format!("{} mapping(s) point at missing files", info.missing.len());
            comment = Some(match comment {
                Some(c) if !c.is_empty() => format!("{c} · {note}"),
                _ => note,
            });
        }
        let mapping_count = info.mappings.len();
        Ok(LoadedPackage {
            path: path.to_path_buf(),
            name: file_name(path),
            enabled,
            defs: info.mappings,
            entry_count: mapping_count,
            total_bytes: info.total_bytes,
            duplicates: info.duplicate_hashes.len(),
            comment,
            kind,
            state: PackageState::Loaded,
        })
    }

    #[derive(Clone, PartialEq, Eq)]
    enum PackageState {
        Loading,
        Loaded,
        Failed(String),
    }

    #[derive(Clone)]
    struct LoadedPackage {
        path: PathBuf,
        name: String,
        enabled: bool,
        defs: Vec<DefEntry>,
        entry_count: usize,
        total_bytes: u64,
        duplicates: usize,
        comment: Option<String>,
        kind: &'static str,
        state: PackageState,
    }

    enum LoadMsg {
        /// Game key the load was started for, so a switch mid-load cannot leak
        /// the old game's packages into the newly selected one.
        Ok(String, Box<LoadedPackage>),
        Err(String, PathBuf, String),
    }

    /// A thumbnail decoded off the UI thread.
    struct ProjThumb {
        gen: u64,
        hash: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    }

    enum ChaosMsg {
        Done(PathBuf, usize, String),
        Err(String),
    }

    struct ProjectRowData {
        hash: u32,
        name: String,
        ext: String,
        hex: String,
        size: String,
        dims: String,
        fmt: String,
        warn: String,
        missing: bool,
    }

    struct ProjectLoaded {
        gen: u64,
        project: project::Project,
        rows: Vec<ProjectRowData>,
        dups: usize,
        missing: usize,
        dup_files: usize,
    }

    enum ProjectMsg {
        Loaded(Box<ProjectLoaded>),
        Err(u64, String),
    }

    /// A game from the installed Steam libraries (the picker's rows).
    #[derive(Clone)]
    struct SteamEntry {
        app_id: u32,
        name: String,
        install_dir: PathBuf,
        last_played: u64,
        header: Option<PathBuf>,
    }

    enum SteamMsg {
        Scanned(Vec<SteamEntry>),
    }

    enum SteamExeMsg {
        Done(u32, Vec<texmod_host::gameinfo::Executable>),
    }

    #[derive(Default)]
    struct SteamBrowser {
        entries: Option<Vec<SteamEntry>>,
        /// Indices into `entries`, after the filter.
        view: Vec<usize>,
        /// Index into `view` of the highlighted game.
        selected: Option<usize>,
        exes: Vec<texmod_host::gameinfo::Executable>,
        exe_index: usize,
        /// App whose executables are being scanned (results for other apps are
        /// stale and ignored).
        exe_app: Option<u32>,
        exes_loading: bool,
        search: String,
        loading: bool,
    }

    /// Files a Play session added, removed when the game exits.
    enum Cleanup {
        RemoveAsi(PathBuf),
        RestoreProxy(PathBuf),
    }
    impl Cleanup {
        fn run(self) {
            match self {
                Cleanup::RemoveAsi(dir) => {
                    let _ = texmod_host::delivery::remove_asi(&dir);
                }
                Cleanup::RestoreProxy(dir) => {
                    let _ = texmod_host::delivery::remove_dropin(&dir);
                }
            }
        }
    }

    // ---------------------------------------------------------------------------
    // State
    // ---------------------------------------------------------------------------

    /// A game this GUI launched and has not seen exit yet.
    #[derive(Clone)]
    struct RunningGame {
        key: String,
        label: String,
        pid: Option<u32>,
        started: std::time::Instant,
    }

    struct State {
        ui: slint::Weak<AppWindow>,
        cfg: Config,
        server: Option<texmod_host::Server>,
        packages: Vec<LoadedPackage>,
        games: BTreeMap<String, GameCfg>,
        game_key: String,
        status: String,
        running: HashMap<String, RunningGame>,
        /// Games whose proxy/ASI was installed only for the current Play session.
        temporary_install: std::collections::HashSet<String>,
        installed: bool,
        run_tx: Sender<String>,
        run_rx: Receiver<String>,

        // game library
        library: Vec<LibraryEntry>,
        library_view: Vec<usize>,
        selected_game: Option<usize>,
        game_search: String,
        game_icons: HashMap<String, slint::Image>,
        /// Decoded artwork by path (`None` caches a failure too).
        image_cache: HashMap<String, Option<slint::Image>>,

        // Steam picker
        steam_window: Option<SteamWindow>,
        steam: SteamBrowser,
        steam_tx: Sender<SteamMsg>,
        steam_rx: Receiver<SteamMsg>,
        steam_exe_tx: Sender<SteamExeMsg>,
        steam_exe_rx: Receiver<SteamExeMsg>,

        // textures tab
        tex_items: Vec<(u32, u32, u32, u32, u64)>,
        tex_view: Vec<(u32, u32, u32, u32, u64)>,
        search_v: String,
        thumbs: HashMap<u32, slint::Image>,
        requested: HashSet<u32>,
        selected_tex: Option<u32>,

        // explorer
        project: Option<project::Project>,
        project_imgs: HashMap<u32, slint::Image>,
        project_rows: Vec<ProjRow>,
        project_view_hashes: Vec<u32>,
        explorer_sel_hash: Option<u32>,
        orig_thumbs: HashMap<u32, slint::Image>,
        project_loading: bool,
        project_progress: String,
        project_gen: u64,
        project_load_gen: u64,
        build_loading: bool,
        build_progress: String,
        project_thumb_total: usize,
        project_thumb_done: usize,
        project_last_push: Option<std::time::Instant>,
        project_dups: usize,
        project_missing: usize,
        project_dup_files: usize,
        explorer: Option<ExplorerWindow>,
        explorer_view_v: i32,
        explorer_search: String,

        // build
        build_dir_v: String,
        manifest_v: Option<PathBuf>,
        use_manifest_v: bool,
        pending_build_dir: Option<PathBuf>,
        build_out_v: String,
        build_comment_v: String,
        update_base_v: String,
        update_dir_v: String,

        // manifest prompt
        manifest_window: Option<ManifestWindow>,

        // chaos mix
        chaos_window: Option<ChaosWindow>,
        chaos_source_v: String,
        chaos_output_v: String,
        chaos_percent: i32,
        chaos_source_percent: i32,
        chaos_aspect: bool,
        chaos_unsafe: bool,
        chaos_add: bool,
        chaos_running: bool,
        chaos_status: String,
        chaos_tx: Sender<ChaosMsg>,
        chaos_rx: Receiver<ChaosMsg>,

        // async
        load_tx: Sender<LoadMsg>,
        load_rx: Receiver<LoadMsg>,
        thumb_tx: Sender<ProjThumb>,
        thumb_rx: Receiver<ProjThumb>,
        project_load_tx: Sender<ProjectMsg>,
        project_load_rx: Receiver<ProjectMsg>,
        bg_tx: Sender<String>,
        bg_rx: Receiver<String>,
        pending_loads: usize,
        /// True once the current game's packages finished loading. Until then the
        /// saved per-game list must not be overwritten: switching games while a
        /// big `.tpf` is still loading would otherwise persist an empty list.
        packages_loaded: bool,

        greeting_dirty: bool,
        dirty_cfg: bool,
        inited: bool,
        last_alive_check: std::time::Instant,
        key_capture: Option<usize>,
    }

    /// Id of the newest launch. Older watchers stand down: with Steam the game is
    /// followed by image name, so several watchers can match the same process and
    /// a stale one would report the wrong exit code and remove the files the
    /// current run installed.
    /// Per-game launch generation. Relaunching one game must not make another
    /// running game's watcher stand down.
    static LAUNCH_GENS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

    fn next_launch_gen(key: &str) -> u64 {
        let mut g = LAUNCH_GENS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = g.iter_mut().find(|(k, _)| k == key) {
            slot.1 = slot.1.wrapping_add(1);
            return slot.1;
        }
        g.push((key.to_string(), 1));
        1
    }

    fn is_current_launch(key: &str, gen: u64) -> bool {
        LAUNCH_GENS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(k, g)| k == key && *g == gen)
    }

    /// Files a previous Play session installed but did not clean up yet (because a
    /// newer launch superseded its watcher). The current watcher restores them
    /// when the game finally exits.
    static PENDING_CLEANUPS: Mutex<Vec<(String, Cleanup)>> = Mutex::new(Vec::new());

    fn queue_cleanup(key: &str, cleanup: Option<Cleanup>) {
        if let Some(c) = cleanup {
            PENDING_CLEANUPS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((key.to_string(), c));
        }
    }

    fn run_pending_cleanups(key: &str) {
        let mut keep = Vec::new();
        let pending =
            std::mem::take(&mut *PENDING_CLEANUPS.lock().unwrap_or_else(|e| e.into_inner()));
        for (k, c) in pending {
            if k == key {
                c.run();
            } else {
                keep.push((k, c));
            }
        }
        PENDING_CLEANUPS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(keep);
    }

    /// Append a line to the GUI lifecycle log (`texmod2-gui.log` in the portable
    /// data dir) and stderr. Free function so background threads can log too.
    fn host_log(line: &str) {
        use std::io::Write;
        eprintln!("{line}");
        let path = texmod_host::data_dir().join("texmod2-gui.log");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(f, "{line}");
        }
    }

    /// The part of a log file written since `offset` (empty when it shrank).
    fn log_since(path: &Path, offset: u64) -> String {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(path) else {
            return String::new();
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len <= offset {
            return String::new();
        }
        let _ = f.seek(SeekFrom::Start(offset));
        let mut out = String::new();
        let _ = f.read_to_string(&mut out);
        out
    }

    /// How the game we launched ended.
    struct Waited {
        code: Option<i32>,
        /// Set when the game process could not be followed (e.g. Steam never
        /// started it).
        note: Option<String>,
    }

    /// Snapshot the current end of each proxy log, so the watcher only reads the
    /// session this launch produced.
    fn log_marks(logs: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        logs.iter()
            .map(|p| {
                (
                    p.clone(),
                    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
                )
            })
            .collect()
    }

    /// Reap a launched game in the background: log its exit code and runtime, and
    /// tell the UI whether the proxy ever saw a D3D9 device. A process that calls
    /// `Direct3DCreate9` but never creates a device either is not the renderer
    /// (launcher/settings tool) or renders with another API — the reported
    /// "no overlay, no textures" cases.
    fn watch_game_exit<F>(
        gen: u64,
        exe_label: String,
        marks: Vec<(PathBuf, u64)>,
        tx: Sender<String>,
        run_tx: Sender<String>,
        run_key: String,
        wait: F,
    ) where
        F: FnOnce() -> Waited + Send + 'static,
    {
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let waited = wait();
            let secs = started.elapsed().as_secs_f64();
            // A newer launch owns the session now; do not report its exit code or
            // touch the files it installed.
            if !is_current_launch(&run_key, gen) {
                host_log(&format!(
                    "exit: {exe_label} superseded by a newer launch (ignored)"
                ));
                return;
            }
            run_pending_cleanups(&run_key);
            let code = waited
                .code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "?".to_string());
            host_log(&format!("exit: {exe_label} code={code} after {secs:.1}s"));
            if let Some(note) = &waited.note {
                host_log(&format!("wait: {note}"));
            }
            let session: String = marks.iter().map(|(p, off)| log_since(p, *off)).collect();
            let created = session.contains("device-created");
            let attempted = session.contains("Direct3DCreate9");
            let lower = session.to_ascii_lowercase();
            let other_api = ["d3d11.dll", "d3d12.dll", "vulkan-1.dll", "opengl32.dll"]
                .iter()
                .find(|m| lower.contains(*m))
                .copied();
            let msg = if attempted && !created {
                match other_api {
                    Some(api) => {
                        host_log(&format!(
                            "diagnosis: {exe_label} never created a D3D9 device and loaded {api} \
                             (exit {code} after {secs:.1}s): it renders with a non-DX9 API"
                        ));
                        format!(
                            "{exe_label} ran for {secs:.0}s without creating a D3D9 device and \
                             loaded {api}, so it renders with a different graphics API. The DX9 \
                             backend cannot hook that - switch the game to its DX9 mode if it has \
                             one (details in texmod2_proxy.log)."
                        )
                    }
                    None => {
                        host_log(&format!(
                            "diagnosis: {exe_label} never created a D3D9 device (exit {code} \
                             after {secs:.1}s)"
                        ));
                        format!(
                            "{exe_label} exited after {secs:.0}s without ever creating a D3D9 \
                             device. If that was a launcher or settings tool, point TexMod2 at the \
                             executable that renders the game (details in texmod2_proxy.log)."
                        )
                    }
                }
            } else if let Some(note) = waited.note {
                format!("{exe_label}: {note}")
            } else if secs < 3.0 {
                // The game stopped before it ever asked for a D3D9 device: it
                // never got as far as rendering, so no delivery method could have
                // hooked it. Steam games are the usual case (they need Steam).
                host_log(&format!(
                    "diagnosis: {exe_label} quit during startup after {secs:.1}s (exit {code}), \
                     before calling Direct3DCreate9"
                ));
                format!(
                    "{exe_label} quit {secs:.1}s after launch, before it touched Direct3D 9. \
                     Steam games usually need \"Launch through Steam\" with the Steam client \
                     running; otherwise check the game's own error dialog/log or its dependencies."
                )
            } else {
                format!("{exe_label} exited (code {code}) after {secs:.0}s.")
            };
            let _ = tx.send(msg);
            let _ = run_tx.send(run_key);
        });
    }

    impl State {
        fn set_status(&mut self, s: impl Into<String>) {
            self.status = s.into();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_status(self.status.clone().into());
            }
        }

        fn log_line(&self, line: &str) {
            host_log(line);
        }

        fn resolve_game(&self) -> Option<PathBuf> {
            if self.cfg.game_exe.is_empty() {
                return None;
            }
            let p = PathBuf::from(&self.cfg.game_exe);
            p.exists().then_some(p)
        }

        fn game_dir(&self) -> Option<PathBuf> {
            self.resolve_game()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        }

        /// Command-line arguments for the next launch: the user's own options
        /// followed by the DX9 switches when that toggle is on.
        fn launch_args(&self) -> Vec<String> {
            build_args(&self.cfg.launch_args, self.cfg.dx9_args)
        }

        /// Pull the launch-option controls into the config. Called on every edit
        /// and again before a launch, so a value typed but not yet committed by
        /// the widget is still used.
        fn sync_launch_opts(&mut self) {
            if let Some(ui) = self.ui.upgrade() {
                self.cfg.launch_args = ui.get_launch_args().to_string();
                self.cfg.dx9_args = ui.get_dx9_args();
                self.cfg.launch_via_steam = ui.get_launch_via_steam();
                self.cfg.launcher_exe = ui.get_launcher_exe().to_string();
            }
        }

        /// Proxy lifecycle logs a launch may write into (portable data dir for
        /// injected/ASI, game folder for drop-in and for Steam launches).
        fn proxy_logs(&self, dir: &Path) -> Vec<PathBuf> {
            vec![
                texmod_host::data_dir().join("texmod2_proxy.log"),
                dir.join("texmod2_proxy.log"),
            ]
        }

        fn game_cfg(&self) -> GameCfg {
            GameCfg {
                packages: self
                    .packages
                    .iter()
                    .map(|p| PackageCfg {
                        path: p.path.display().to_string(),
                        enabled: p.enabled,
                    })
                    .collect(),
                launch_args: self.cfg.launch_args.clone(),
                dx9_args: self.cfg.dx9_args,
                launch_via_steam: self.cfg.launch_via_steam,
                launcher_exe: self.cfg.launcher_exe.clone(),
                delivery: self.cfg.delivery.clone(),
                asi_override: self.cfg.asi_override,
                installed: self.installed,
                out_dir: self.cfg.out_dir.clone(),
            }
        }

        fn config(&self) -> Config {
            let mut games = self.games.clone();
            if self.packages_loaded && !self.game_key.is_empty() {
                games.insert(self.game_key.clone(), self.game_cfg());
            }
            Config {
                packages: Vec::new(),
                games,
                library: self.library.clone(),
                game_exe: self.cfg.game_exe.clone(),
                proxy_path: self.cfg.proxy_path.clone(),
                out_dir: self.cfg.out_dir.clone(),
                format: self.cfg.format.clone(),
                save_all: self.cfg.save_all,
                cache_all: self.cfg.cache_all,
                filter_drawn: self.cfg.filter_drawn,
                settings_rev: self.cfg.settings_rev,
                opacity: self.cfg.opacity,
                replace_overlay: self.cfg.replace_overlay,
                log_key: self.cfg.log_key,
                overlay_key: self.cfg.overlay_key,
                prev_key: self.cfg.prev_key,
                next_key: self.cfg.next_key,
                reload_key: self.cfg.reload_key,
                highlight: self.cfg.highlight,
                test_pattern: self.cfg.test_pattern,
                delivery: self.cfg.delivery.clone(),
                asi_override: self.cfg.asi_override,
                last_used: self.cfg.last_used.clone(),
                launch_args: self.cfg.launch_args.clone(),
                dx9_args: self.cfg.dx9_args,
                launch_via_steam: self.cfg.launch_via_steam,
                launcher_exe: self.cfg.launcher_exe.clone(),
                delivery_per_game: true,
                launch_options_per_game: true,
                build_compress: self.cfg.build_compress,
                build_mipmaps: self.cfg.build_mipmaps,
                tex_min_size: self.cfg.tex_min_size,
                tex_format: self.cfg.tex_format.clone(),
                tex_sort: self.cfg.tex_sort,
            }
        }

        fn start_server(&mut self) {
            if self.server.is_none() {
                match texmod_host::Server::start(texmod_host::PIPE_NAME) {
                    Ok(s) => self.server = Some(s),
                    Err(e) => self.set_status(format!("Server failed to start: {e}")),
                }
            }
        }

        #[cfg(windows)]
        fn prepare_discovery(&self, _dir: &Path) -> Result<(), String> {
            Ok(())
        }

        #[cfg(not(windows))]
        fn prepare_discovery(&self, dir: &Path) -> Result<(), String> {
            match &self.server {
                Some(s) => s
                    .write_discovery(dir)
                    .map(|_| ())
                    .map_err(|e| format!("could not write IPC discovery file: {e}")),
                None => Err("IPC server is not running".into()),
            }
        }

        fn spawn_load(&mut self, path: PathBuf, enabled: bool) {
            self.pending_loads += 1;
            let tx = self.load_tx.clone();
            let key = self.game_key.clone();
            let error_path = path.clone();
            std::thread::spawn(move || {
                let msg = match read_package(&path, enabled) {
                    Ok(p) => LoadMsg::Ok(key, Box::new(p)),
                    Err(e) => LoadMsg::Err(key, error_path, e),
                };
                let _ = tx.send(msg);
            });
        }

        /// Insert the package row before its `.tpf` is read, so the list appears
        /// immediately when a game is selected (large packages take a moment).
        fn add_pending_package(&mut self, path: PathBuf, enabled: bool) {
            if self.packages.iter().any(|p| p.path == path) {
                return;
            }
            self.packages.push(LoadedPackage {
                name: file_name(&path),
                path,
                enabled,
                defs: Vec::new(),
                entry_count: 0,
                total_bytes: 0,
                duplicates: 0,
                comment: None,
                kind: "",
                state: PackageState::Loading,
            });
            self.greeting_dirty = true;
            self.dirty_cfg = true;
            self.push_game_state();
        }

        fn fail_placeholder(&mut self, path: &Path, why: String) {
            if let Some(p) = self.packages.iter_mut().find(|p| p.path == path) {
                p.enabled = false;
                p.state = PackageState::Failed(why);
            }
        }

        /// Queue every remembered package for the current game: rows are visible
        /// immediately, files are read in the background (or marked failed).
        fn queue_saved_packages(&mut self, saved: Vec<PackageCfg>) {
            for pc in saved {
                let path = PathBuf::from(&pc.path);
                if !self.packages.iter().any(|p| p.path == path) {
                    self.packages.push(LoadedPackage {
                        name: file_name(&path),
                        path: path.clone(),
                        enabled: pc.enabled,
                        defs: Vec::new(),
                        entry_count: 0,
                        total_bytes: 0,
                        duplicates: 0,
                        comment: None,
                        kind: "",
                        state: PackageState::Loading,
                    });
                }
                if path.is_file() {
                    self.spawn_load(path, pc.enabled);
                    self.packages_loaded = false;
                } else {
                    self.fail_placeholder(&path, "file not found".into());
                }
            }
            self.greeting_dirty = true;
            self.dirty_cfg = true;
            self.push_game_state();
        }

        fn refresh_greeting(&self) {
            let paths: Vec<String> = if self.cfg.cache_all {
                Vec::new()
            } else {
                self.packages
                    .iter()
                    .filter(|p| p.enabled && p.state == PackageState::Loaded)
                    .map(|p| p.path.display().to_string())
                    .collect()
            };
            let packages_msg = ServerMessage::SetPackages { paths };
            let settings = vec![
                ServerMessage::SetLogging {
                    enabled: true,
                    save_all: self.cfg.save_all,
                    output_dir: self.cfg.out_dir.clone(),
                    format: self.cfg.format.clone(),
                    log_key: self.cfg.log_key,
                    overlay_key: self.cfg.overlay_key,
                    prev_key: self.cfg.prev_key,
                    next_key: self.cfg.next_key,
                    reload_key: self.cfg.reload_key,
                },
                ServerMessage::SetFlags {
                    filter_drawn: self.cfg.filter_drawn,
                    opacity: self.cfg.opacity,
                    replace_overlay: self.cfg.replace_overlay,
                    rev: self.cfg.settings_rev,
                },
                ServerMessage::SetTestPattern {
                    enabled: self.cfg.test_pattern,
                },
                ServerMessage::SetHighlight {
                    hash: self.selected_tex.unwrap_or(0),
                    enabled: self.cfg.highlight,
                },
            ];
            if let Some(s) = &self.server {
                let exe = Path::new(&self.cfg.game_exe)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let cache_msg = ServerMessage::SetCache {
                    enabled: self.cfg.cache_all,
                    dir: cache_dir_for_game(&self.cfg.game_exe).display().to_string(),
                };
                // Package lists and the original cache are per game; logging/overlay
                // settings are global.
                let mut greeting = vec![cache_msg.clone(), packages_msg.clone()];
                greeting.extend(settings.iter().cloned());
                s.set_greeting_for(&exe, greeting);
                s.broadcast_to_exe(&exe, cache_msg);
                s.broadcast_to_exe(&exe, packages_msg);
                for m in settings {
                    s.broadcast(m);
                }
            }
        }

        fn set_game(&mut self, new_exe: String) {
            let prev = std::mem::take(&mut self.game_key);
            if self.packages_loaded {
                self.games.insert(prev, self.game_cfg());
            }
            self.cfg.game_exe = new_exe;
            self.game_key = game_key_of(&self.cfg.game_exe);
            self.packages.clear();
            self.packages_loaded = true;
            if let Some(g) = self.games.get(&self.game_key).cloned() {
                self.cfg.launch_args = g.launch_args;
                self.cfg.dx9_args = g.dx9_args;
                self.cfg.launch_via_steam = g.launch_via_steam;
                self.cfg.launcher_exe = g.launcher_exe;
                self.cfg.delivery = g.delivery;
                self.cfg.asi_override = g.asi_override;
                self.installed = g.installed;
                self.cfg.out_dir = if g.out_dir.is_empty() {
                    default_out_dir_for_exe(&self.cfg.game_exe)
                } else {
                    g.out_dir
                };
                self.queue_saved_packages(g.packages);
            } else {
                self.cfg.launch_args.clear();
                self.cfg.dx9_args = false;
                self.cfg.launch_via_steam = false;
                self.cfg.launcher_exe.clear();
                self.cfg.delivery = default_delivery();
                self.cfg.asi_override = false;
                self.installed = false;
                self.cfg.out_dir = default_out_dir_for_exe(&self.cfg.game_exe);
            }
            self.greeting_dirty = true;
            self.dirty_cfg = true;
            self.push_game_state();
            if self.chaos_window.is_some() {
                self.push_chaos();
            }
        }

        fn start_running(&mut self, key: String, label: String, pid: Option<u32>) {
            self.running.insert(
                key.clone(),
                RunningGame {
                    key,
                    label,
                    pid,
                    started: std::time::Instant::now(),
                },
            );
            self.push_game_state();
            self.push_library();
        }

        fn clear_running(&mut self, key: &str) {
            if self.running.remove(key).is_some() {
                self.temporary_install.remove(key);
                self.push_game_state();
                self.push_library();
            }
        }

        /// Force-terminate the selected game. Other running games are untouched.
        /// A watcher still reaps it and removes this session's files.
        fn force_stop_game(&mut self) {
            let Some(run) = self.running.get(&self.game_key).cloned() else {
                self.set_status("This game is not running.");
                return;
            };
            let image = Path::new(&self.cfg.game_exe)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| run.label.clone());
            let mut pids = Vec::new();
            if let Some(pid) = run.pid {
                pids.push(pid);
            } else {
                pids.extend(texmod_host::process::find_images(&image));
            }
            pids.sort_unstable();
            pids.dedup();
            if pids.is_empty() {
                self.clear_running(&run.key);
                run_pending_cleanups(&run.key);
                self.set_status(format!("{} is no longer running.", run.label));
                return;
            }
            let answer = rfd::MessageDialog::new()
                .set_title("Force stop")
                .set_description(format!(
                    "Force-stop {} (pid {})?\n\nThis is the same as ending it in Task \
                     Manager; unsaved game progress is lost. TexMod2 removes its temporary \
                     files afterwards.",
                    run.label,
                    pids.iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                return;
            }
            let mut stopped = 0usize;
            for pid in pids {
                if texmod_host::process::terminate(pid) {
                    stopped += 1;
                }
            }
            if stopped == 0 {
                self.set_status("Could not stop the game (access denied?).");
            } else {
                self.set_status(format!(
                    "Force-stopping {} ({} process{}).",
                    run.label,
                    stopped,
                    if stopped == 1 { "" } else { "es" }
                ));
            }
        }

        fn block_when_running(&mut self, action: &str) -> bool {
            if let Some(r) = self.running.get(&self.game_key) {
                self.set_status(format!(
                    "{} is running — close it before {action}.",
                    r.label
                ));
                true
            } else {
                false
            }
        }

        fn push_game_state(&self) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_game_exe(self.cfg.game_exe.clone().into());
                ui.set_game_running(self.running.contains_key(&self.game_key));
                ui.set_delivery(delivery_index(&self.cfg.delivery));
                ui.set_delivery_note(self.delivery_note().into());
                ui.set_last_used(self.cfg.last_used.clone().into());
                ui.set_launch_args(self.cfg.launch_args.clone().into());
                ui.set_dx9_args(self.cfg.dx9_args);
                ui.set_launch_via_steam(self.cfg.launch_via_steam);
                ui.set_launcher_exe(self.cfg.launcher_exe.clone().into());
                ui.set_packages(ModelRc::new(VecModel::from(
                    self.packages
                        .iter()
                        .map(|p| {
                            let (loading, failed, status) = match &p.state {
                                PackageState::Loading => (true, false, String::new()),
                                PackageState::Loaded => {
                                    let mut s = format!("{} tex · {}", p.entry_count, p.kind);
                                    if p.duplicates > 0 {
                                        s.push_str(&format!(" · {} dup", p.duplicates));
                                    }
                                    (false, false, s)
                                }
                                PackageState::Failed(e) => (false, true, e.clone()),
                            };
                            PackageRow {
                                name: p.name.clone().into(),
                                enabled: p.enabled,
                                loading,
                                failed,
                                status: status.into(),
                            }
                        })
                        .collect::<Vec<_>>(),
                )));
                let (summary, conflicts) = self.package_report();
                ui.set_package_summary(summary.into());
                ui.set_package_conflicts(conflicts.into());
                ui.set_package_comment(self.package_comments().into());
                let installed = self.installed_kind();
                let temporary = self.temporary_install.contains(&self.game_key);
                let (status, warn) = if temporary {
                    (
                        format!("● Temporarily installed · {}", installed.unwrap_or("proxy")),
                        false,
                    )
                } else {
                    self.install_summary(installed)
                };
                let status = if self.running.contains_key(&self.game_key) {
                    format!("{status} · ● Running")
                } else {
                    status
                };
                ui.set_installed(!temporary && installed.is_some());
                ui.set_install_status(status.into());
                ui.set_install_warn(warn);
            }
        }

        /// Open one or more package/texture files and add them to the list.
        fn add_package_dialog(&mut self) {
            let Some(paths) = rfd::FileDialog::new()
                .add_filter(
                    "TexMod package or texture",
                    &["tpf", "zip", "dds", "png", "jpg", "jpeg", "bmp", "tga"],
                )
                .pick_files()
            else {
                return;
            };
            for path in paths {
                if let Some(pos) = self.packages.iter().position(|p| p.path == path) {
                    if !matches!(self.packages[pos].state, PackageState::Failed(_)) {
                        continue;
                    }
                    self.packages.remove(pos);
                }
                self.add_pending_package(path.clone(), true);
                if path.is_file() {
                    self.spawn_load(path, true);
                } else {
                    self.fail_placeholder(&path, "file not found".into());
                }
            }
            self.push_game_state();
        }

        /// Re-read the enabled packages in the running game (edited textures).
        fn reload_packages_now(&mut self) {
            if let Some(server) = &self.server {
                // Make sure the game has the current path list before asking it to
                // re-read, so a package enabled just now is included.
                self.refresh_greeting();
                server.broadcast(ServerMessage::Reload);
                self.set_status("Asked the game to reload its packages.");
            } else {
                self.set_status("No game is connected yet.");
            }
        }

        fn load_enabled_packages(&mut self) -> Result<Vec<Package>, String> {
            let paths: Vec<(String, PathBuf)> = self
                .packages
                .iter()
                .filter(|p| p.enabled && p.state == PackageState::Loaded)
                .map(|p| (p.name.clone(), p.path.clone()))
                .collect();
            if paths.is_empty() {
                return Err("Enable at least one loaded package first.".into());
            }
            let mut out = Vec::new();
            for (name, path) in paths {
                match Package::from_path(&path) {
                    Ok(pkg) => out.push(pkg),
                    Err(e) => return Err(format!("{name}: {e}")),
                }
            }
            Ok(out)
        }

        /// Merge the enabled packages into an editable project folder and open it
        /// in the Build tab. This is the "edit an existing mod" workflow: extract,
        /// edit the textures, build again.
        fn extract_enabled_packages(&mut self) {
            let packages = match self.load_enabled_packages() {
                Ok(p) => p,
                Err(e) => {
                    self.set_status(e);
                    return;
                }
            };
            let Some(dest) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            if dest.join("texmod.def").exists() {
                self.set_status("That folder already has a texmod.def; choose an empty folder.");
                return;
            }
            let merged = texmod_core::package::merge(&packages, None);
            match merged.extract_to(&dest) {
                Ok((n, manifest)) => {
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_build_mode(0);
                    }
                    self.build_dir_v = dest.display().to_string();
                    self.manifest_v = Some(manifest);
                    self.use_manifest_v = true;
                    self.build_out_v = dest.join("updated.tpf").display().to_string();
                    self.load_project();
                    self.set_status(format!(
                        "Extracted {n} textures to {} — edit them, then Build.",
                        dest.display()
                    ));
                }
                Err(e) => self.set_status(format!("Extract failed: {e}")),
            }
        }

        /// Merge the enabled packages into one `.tpf`/`.zip` chosen by the user.
        fn merge_enabled_packages(&mut self) {
            let packages = match self.load_enabled_packages() {
                Ok(p) => p,
                Err(e) => {
                    self.set_status(e);
                    return;
                }
            };
            let Some(out) = rfd::FileDialog::new()
                .add_filter("TexMod package", &["tpf"])
                .add_filter("uMod ZIP package", &["zip"])
                .set_file_name("merged.tpf")
                .save_file()
            else {
                return;
            };
            let merged = texmod_core::package::merge(&packages, None);
            let ext = out
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let result = match ext.as_str() {
                "zip" => merged.to_zip(),
                _ => merged.to_tpf(),
            };
            match result.and_then(|bytes| {
                std::fs::write(&out, bytes)
                    .map(|_| merged.entries.len())
                    .map_err(Into::into)
            }) {
                Ok(n) => self.set_status(format!("Merged {n} textures into {}.", out.display())),
                Err(e) => self.set_status(format!("Merge failed: {e}")),
            }
        }

        /// Import any `.tpf`/`.zip`/texture mod into a folder and open it as a
        /// project (same result as Extract enabled, but for a file not loaded).
        fn import_package_into_build(&mut self) {
            let Some(file) = rfd::FileDialog::new()
                .add_filter("TexMod package", &["tpf", "zip"])
                .add_filter("Texture", &["dds", "png", "jpg", "jpeg", "bmp", "tga"])
                .pick_file()
            else {
                return;
            };
            let Some(dest) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            if dest.join("texmod.def").exists() {
                self.set_status("That folder already has a texmod.def; choose an empty folder.");
                return;
            }
            match project::import_package(&file, &dest) {
                Ok(p) => {
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_build_mode(0);
                    }
                    self.build_dir_v = dest.display().to_string();
                    self.manifest_v = Some(p.manifest.clone());
                    self.use_manifest_v = true;
                    self.build_out_v = dest.join("updated.tpf").display().to_string();
                    self.project_imgs.clear();
                    self.load_project();
                    self.set_status(format!(
                        "Imported {} into {} — edit, then Build.",
                        file.display(),
                        dest.display()
                    ));
                }
                Err(e) => self.set_status(format!("Import failed: {e}")),
            }
        }

        fn build_folder(&self) -> Option<PathBuf> {
            self.project.as_ref().map(|p| p.dir.clone()).or_else(|| {
                (!self.build_dir_v.is_empty()).then(|| PathBuf::from(&self.build_dir_v))
            })
        }

        // --- Chaos Mix -------------------------------------------------------

        fn open_chaos(&mut self) {
            if self.chaos_output_v.is_empty() {
                let dir = if !self.cfg.out_dir.is_empty() {
                    PathBuf::from(&self.cfg.out_dir)
                } else {
                    self.build_folder()
                        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
                };
                self.chaos_output_v = dir.join("chaos.tpf").display().to_string();
            }
            self.push_chaos();
            if let Some(w) = &self.chaos_window {
                let _ = w.show();
            }
            dark_title_bars();
        }

        fn push_chaos(&mut self) {
            let Some(w) = &self.chaos_window else { return };
            let (_targets, info) = self.chaos_targets();
            w.set_source(self.chaos_source_v.clone().into());
            w.set_output(self.chaos_output_v.clone().into());
            w.set_percent(self.chaos_percent as f32);
            w.set_source_percent(self.chaos_source_percent as f32);
            w.set_match_mode(if self.chaos_unsafe {
                2
            } else if self.chaos_aspect {
                1
            } else {
                0
            });
            w.set_add_package(self.chaos_add);
            w.set_target_info(info.into());
            w.set_status(self.chaos_status.clone().into());
            w.set_running(self.chaos_running);
        }

        fn chaos_targets(&self) -> (Vec<texmod_core::chaos::ChaosTarget>, String) {
            let game = self
                .selected_game
                .and_then(|i| self.library.get(i))
                .map(display_name)
                .unwrap_or_else(|| "no game selected".into());
            let exe = self.cfg.game_exe.clone();
            if exe.is_empty() {
                return (Vec::new(), "Select a target game first.".into());
            }
            let cache = texmod_core::address_cache::load(&texmod_host::data_dir(), &exe);
            let (cached, cache_note) = match &cache {
                texmod_core::address_cache::CacheStatus::Valid(c) => (
                    c.addresses.clone(),
                    format!("{} cached address(es)", c.addresses.len()),
                ),
                texmod_core::address_cache::CacheStatus::Stale(c) => (
                    Vec::new(),
                    format!(
                        "cache from an older build ({} address(es)) — launch once to refresh",
                        c.addresses.len()
                    ),
                ),
                texmod_core::address_cache::CacheStatus::Corrupt => (
                    Vec::new(),
                    "cache unreadable — launch once to refresh".into(),
                ),
                texmod_core::address_cache::CacheStatus::Missing => (
                    Vec::new(),
                    "no cached addresses yet — launch this game once through TexMod2".into(),
                ),
            };
            let mut live = Vec::new();
            if let Some(server) = &self.server {
                let want_norm = texmod_core::address_cache::normalize_exe(&exe);
                let want_leaf = Path::new(&exe)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_ascii_lowercase());
                let want_dir = Path::new(&exe)
                    .parent()
                    .map(|p| texmod_core::address_cache::normalize_exe(&p.to_string_lossy()));
                for g in server.games() {
                    let path_norm = texmod_core::address_cache::normalize_exe(&g.exe_path);
                    let leaf_match = Path::new(&g.exe)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase())
                        .is_some_and(|n| want_leaf.as_ref() == Some(&n));
                    let dir_match = want_dir.as_ref().is_some_and(|d| {
                        texmod_core::address_cache::normalize_exe(&g.exe_path).starts_with(d)
                    });
                    if path_norm == want_norm || (g.exe_path.is_empty() && leaf_match) || dir_match
                    {
                        for (hash, w, h, fmt, _) in server.textures(g.id) {
                            if w > 0 && h > 0 {
                                live.push(texmod_core::address_cache::TextureAddress {
                                    hash,
                                    width: w,
                                    height: h,
                                    format: fmt,
                                });
                            }
                        }
                    }
                }
            }
            let live_count = live.len();
            let mut merged: std::collections::BTreeMap<
                u32,
                texmod_core::address_cache::TextureAddress,
            > = cached.into_iter().map(|a| (a.hash, a)).collect();
            for a in live {
                merged.insert(a.hash, a);
            }
            let targets = merged
                .values()
                .map(|a| texmod_core::chaos::ChaosTarget {
                    hash: a.hash,
                    width: a.width,
                    height: a.height,
                    format: fmt_name(a.format),
                })
                .collect::<Vec<_>>();
            let info = if targets.is_empty() {
                format!("Target: {game} — {cache_note}. Nothing to mix yet.")
            } else {
                format!(
                    "Target: {game} — {cache_note}, {live_count} live address(es), {} usable total.",
                    targets.len()
                )
            };
            (targets, info)
        }

        fn generate_chaos(&mut self) {
            if self.chaos_running {
                return;
            }
            if let Some(w) = &self.chaos_window {
                self.chaos_source_v = w.get_source().to_string();
                self.chaos_output_v = w.get_output().to_string();
                self.chaos_percent = w.get_percent().round() as i32;
                self.chaos_source_percent = w.get_source_percent().round() as i32;
                let mode = w.get_match_mode();
                self.chaos_aspect = mode == 1;
                self.chaos_unsafe = mode == 2;
                self.chaos_add = w.get_add_package();
            }
            let source = PathBuf::from(self.chaos_source_v.trim());
            let out = PathBuf::from(self.chaos_output_v.trim());
            if !source.is_dir() {
                self.chaos_status = "Choose the donor texture folder first.".into();
                self.push_chaos();
                return;
            }
            if out.as_os_str().is_empty() {
                self.chaos_status = "Choose an output .tpf path.".into();
                self.push_chaos();
                return;
            }
            let (targets, target_info) = self.chaos_targets();
            if targets.is_empty() {
                self.chaos_status = format!(
                    "No texture addresses for this game yet ({target_info}). Launch it once \
                     through TexMod2, then come back."
                );
                self.push_chaos();
                return;
            }
            let options = texmod_core::chaos::ChaosOptions {
                source_percent: self.chaos_source_percent.clamp(1, 100) as u32,
                percent: self.chaos_percent.clamp(1, 100) as u32,
                aspect_fallback: self.chaos_aspect,
                unsafe_mode: self.chaos_unsafe,
                mipmaps: self.cfg.build_mipmaps,
            };
            self.chaos_running = true;
            self.chaos_status = format!("Mixing {} target slots…", targets.len());
            self.push_chaos();
            let tx = self.chaos_tx.clone();
            let source = source.clone();
            let out = out.clone();
            let target_exe = self.cfg.game_exe.clone();
            std::thread::spawn(move || {
                let result = texmod_core::chaos::scan_sources(&source, true).and_then(|sources| {
                    let seed = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(0x5EED);
                    texmod_core::chaos::generate(&sources, &targets, &options, seed, None).and_then(
                        |r| {
                            std::fs::write(&out, &r.tpf)?;
                            Ok((out, r.mappings.len()))
                        },
                    )
                });
                match result {
                    Ok((path, n)) => {
                        let _ = tx.send(ChaosMsg::Done(path, n, target_exe));
                    }
                    Err(e) => {
                        let _ = tx.send(ChaosMsg::Err(e.to_string()));
                    }
                }
            });
        }

        fn chaos_done(&mut self, path: PathBuf, mappings: usize, target_exe: String) {
            self.chaos_running = false;
            self.chaos_status = format!("Wrote {} ({mappings} texture(s)).", path.display());
            if self.chaos_add && exe_key(&target_exe) == exe_key(&self.cfg.game_exe) {
                self.add_pending_package(path.clone(), true);
                self.spawn_load(path, true);
                self.chaos_status
                    .push_str(" Added to this game's package list — launch it with Play.");
            } else if self.chaos_add {
                self.chaos_status
                    .push_str(" The selected game changed; not added to the new game.");
            }
            self.push_chaos();
            self.push_game_state();
        }

        fn offer_built_package(&mut self, out: &str) {
            let path = PathBuf::from(out);
            let answer = rfd::MessageDialog::new()
                .set_title("Texture pack built")
                .set_description(format!(
                    "Built {out}.\n\nAdd it to the loaded packages for the selected game?"
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer == rfd::MessageDialogResult::Yes {
                self.add_pending_package(path.clone(), true);
                self.spawn_load(path, true);
                self.set_status(format!("Built {out} — added to loaded packages."));
            } else {
                self.set_status(format!("Built {out}."));
            }
        }

        /// TexModTools' "compress textures for TPF" step: convert every PNG/JPEG/
        /// BMP/TGA in the project folder to DDS in place (non-destructive: an
        /// existing DDS is kept), then reload the project.
        fn convert_build_folder(&mut self) {
            let Some(dir) = self.build_folder() else {
                self.set_status("Choose a textures folder first.");
                return;
            };
            match convert::convert_dir(&dir, "dds", self.dds_options(), false, true) {
                Ok(report) => {
                    self.load_project();
                    let extra = report
                        .failed
                        .first()
                        .map(|(p, e)| format!(" First failure: {}: {e}", p.display()))
                        .unwrap_or_default();
                    self.set_status(format!("Converted to DDS: {}.{extra}", report.summary()));
                }
                Err(e) => self.set_status(format!("Convert failed: {e}")),
            }
        }

        /// Write `<name>_a.png` masks and remove alpha from the source PNGs.
        fn split_alpha_build_folder(&mut self) {
            let Some(dir) = self.build_folder() else {
                self.set_status("Choose a textures folder first.");
                return;
            };
            match convert::split_alpha_dir(&dir, true) {
                Ok(report) => {
                    self.load_project();
                    self.set_status(format!(
                        "Split alpha: {} mask(s), {} without transparency, {} failed.",
                        report.split.len(),
                        report.skipped,
                        report.failed.len()
                    ));
                }
                Err(e) => self.set_status(format!("Alpha split failed: {e}")),
            }
        }

        /// Comments/author notes from enabled packages (TexMod showed these when a
        /// package was opened).
        fn package_comments(&self) -> String {
            let mut lines = Vec::new();
            for p in self
                .packages
                .iter()
                .filter(|p| p.enabled && p.state == PackageState::Loaded)
            {
                if let Some(c) = p
                    .comment
                    .as_ref()
                    .map(|c| c.trim())
                    .filter(|c| !c.is_empty())
                {
                    if lines.len() < 4 {
                        lines.push(format!("{}: {c}", p.name));
                    } else {
                        lines.push("…".to_string());
                        break;
                    }
                }
            }
            lines.join("\n")
        }

        /// Package list summary plus hash conflicts between enabled packages.
        /// First package wins at load time, so a conflict means a lower package's
        /// texture is silently masked.
        fn package_report(&self) -> (String, String) {
            let enabled: Vec<&LoadedPackage> = self
                .packages
                .iter()
                .filter(|p| p.enabled && p.state == PackageState::Loaded)
                .collect();
            if enabled.is_empty() {
                return (String::new(), String::new());
            }
            let entries: usize = enabled.iter().map(|p| p.entry_count).sum();
            let bytes: u64 = enabled.iter().map(|p| p.total_bytes).sum();
            let summary = format!(
                "{} of {} enabled · {} textures · {}",
                enabled.len(),
                self.packages.len(),
                entries,
                human_size(bytes)
            );
            let mut owners: HashMap<u32, Vec<String>> = HashMap::new();
            for p in &enabled {
                for e in &p.defs {
                    let list = owners.entry(e.hash).or_default();
                    if !list.contains(&p.name) {
                        list.push(p.name.clone());
                    }
                }
            }
            let mut archives: Vec<String> = owners
                .into_values()
                .filter(|names| names.len() > 1)
                .flatten()
                .collect();
            archives.sort();
            archives.dedup();
            if archives.is_empty() {
                return (summary, String::new());
            }
            let text = format!(
                "Archives containing the same textures: {}",
                archives.join(", ")
            );
            (summary, text)
        }

        /// Short explanation under the delivery selector, including the loader
        /// actually found in this game folder.
        fn delivery_note(&self) -> String {
            let delivery = texmod_host::Delivery::parse(&self.cfg.delivery);
            let loader = self
                .game_dir()
                .and_then(|dir| texmod_host::delivery::asi_loader_description(&dir));
            let note = match delivery {
                texmod_host::Delivery::Auto => match loader {
                    Some(loader) => format!(
                        "Injects (no files); falls back to ASI ({loader}), then the drop-in proxy."
                    ),
                    None => "Injects (no files); falls back to the drop-in proxy.".into(),
                },
                texmod_host::Delivery::Asi => match loader {
                    Some(loader) => format!("ASI loader found: {loader}"),
                    None => "No ASI loader found in the game folder.".into(),
                },
                texmod_host::Delivery::Inject => {
                    "Injects the DLL; writes nothing into the game folder.".into()
                }
                texmod_host::Delivery::DropIn => {
                    "Installs d3d9.dll (the original is backed up).".into()
                }
            };
            if self.running.contains_key(&self.game_key) {
                format!("{note} Locked while the game runs.")
            } else {
                note
            }
        }

        /// Which TexMod2 file is currently installed in the game folder.
        fn installed_kind(&self) -> Option<&'static str> {
            let dir = self.game_dir()?;
            let dll = dir.join(texmod_host::delivery::PROXY_FILE);
            if dll.is_file() && contains_marker(&dll) {
                return Some("d3d9.dll (drop-in)");
            }
            let asi = dir.join(texmod_host::delivery::ASI_FILE);
            if asi.is_file() && contains_marker(&asi) {
                return Some("texmod2.asi (ASI)");
            }
            None
        }

        fn install_summary(&self, installed: Option<&str>) -> (String, bool) {
            if let Some(kind) = installed {
                return (format!("● Installed · {kind}"), false);
            }
            if self.cfg.game_exe.is_empty() {
                return (String::new(), false);
            }
            if !Path::new(&self.cfg.game_exe).is_file() {
                return ("● Not installed · executable not found".into(), true);
            }
            let (_, backup) = self.proxy_status();
            if self.foreign_d3d9() {
                return (
                    "● Not installed · an existing d3d9.dll will be backed up".into(),
                    true,
                );
            }
            if backup {
                return ("● Not installed · d3d9.dll backup present".into(), true);
            }
            (
                "● Not installed · Play applies mods for one session".into(),
                false,
            )
        }

        // --- game library -----------------------------------------------------

        /// Decoded artwork for a path, cached (decoding a JPEG for every filter
        /// keystroke would be wasteful).
        fn artwork(&mut self, path: Option<&Path>) -> (slint::Image, bool) {
            let Some(path) = path else {
                return (slint::Image::default(), false);
            };
            let key = path.to_string_lossy().to_ascii_lowercase();
            if let Some(cached) = self.image_cache.get(&key) {
                return match cached {
                    Some(img) => (img.clone(), true),
                    None => (slint::Image::default(), false),
                };
            }
            let decoded = load_image(path);
            self.image_cache.insert(key, decoded.clone());
            match decoded {
                Some(img) => (img, true),
                None => (slint::Image::default(), false),
            }
        }

        /// Icon for a library entry: the executable's own icon, falling back to
        /// Steam's cached capsule art, then to a generated letter tile.
        fn library_row_icon(&mut self, entry: &LibraryEntry) -> (slint::Image, bool) {
            let key = format!(
                "{}#{}",
                entry.exe.to_ascii_lowercase(),
                entry.app_id.unwrap_or(0)
            );
            if let Some(img) = self.game_icons.get(&key) {
                return (img.clone(), true);
            }
            let path = Path::new(&entry.exe);
            let mut icon = None;
            if path.is_file() {
                if let Some(bitmap) = texmod_host::gameinfo::executable_icon(path, 96) {
                    icon = rgba_image(&bitmap.rgba, bitmap.width, bitmap.height);
                }
            }
            if icon.is_none() {
                if let Some(id) = entry.app_id {
                    let header = texmod_host::steam::header_image(id);
                    let (img, has) = self.artwork(header.as_deref());
                    if has {
                        icon = Some(img);
                    }
                }
            }
            match icon {
                Some(img) => {
                    self.game_icons.insert(key, img.clone());
                    (img, true)
                }
                None => (slint::Image::default(), false),
            }
        }

        fn push_library(&mut self) {
            let q = self.game_search.to_lowercase();
            let items: Vec<(usize, String, String)> = self
                .library
                .iter()
                .enumerate()
                .map(|(i, e)| (i, display_name(e), entry_subtitle(e)))
                .filter(|(_, name, _)| q.is_empty() || name.to_lowercase().contains(&q))
                .collect();
            self.library_view.clear();
            let mut rows = Vec::with_capacity(items.len());
            let running_keys: std::collections::HashSet<String> =
                self.running.keys().cloned().collect();
            for (i, name, subtitle) in items {
                self.library_view.push(i);
                let entry = self.library[i].clone();
                let (icon, has_icon) = self.library_row_icon(&entry);
                let running = running_keys.contains(&game_key_of(&entry.exe));
                rows.push(GameRow {
                    name: name.clone().into(),
                    subtitle: subtitle.into(),
                    icon,
                    has_icon,
                    initial: initial_of(&name).into(),
                    tint: tint_of(&name),
                    running,
                });
            }
            let selected = self
                .selected_game
                .and_then(|idx| self.library_view.iter().position(|&i| i == idx))
                .map(|i| i as i32)
                .unwrap_or(-1);
            if let Some(ui) = self.ui.upgrade() {
                ui.set_games(ModelRc::new(VecModel::from(rows)));
                ui.set_selected_game(selected);
            }
            self.push_header();
        }

        fn push_header(&self) {
            let Some(ui) = self.ui.upgrade() else {
                return;
            };
            let Some(entry) = self.selected_game.and_then(|i| self.library.get(i)) else {
                ui.set_game_name("".into());
                ui.set_game_subtitle("".into());
                ui.set_can_play(false);
                return;
            };
            ui.set_game_name(display_name(entry).into());
            let meta = match entry.source.as_str() {
                "steam" => match entry.app_id {
                    Some(id) => format!("Steam app {id}"),
                    None => "Steam".into(),
                },
                _ => "Local install".into(),
            };
            ui.set_game_subtitle(meta.into());
            ui.set_can_play(Path::new(&entry.exe).is_file());
        }

        fn select_library(&mut self, idx: usize) {
            let Some(entry) = self.library.get(idx).cloned() else {
                return;
            };
            self.selected_game = Some(idx);
            if self.cfg.game_exe != entry.exe {
                self.set_game(entry.exe.clone());
            }
            self.push_library();
            self.dirty_cfg = true;
        }

        fn add_library(&mut self, name: String, exe: String, app_id: Option<u32>, source: &str) {
            let exe = normalize_exe(&exe);
            let existing = self
                .library
                .iter()
                .position(|e| exe_key(&e.exe) == exe_key(&exe))
                .or_else(|| {
                    app_id.and_then(|id| {
                        self.library
                            .iter()
                            .position(|e| e.source == "steam" && e.app_id == Some(id))
                    })
                });
            if let Some(idx) = existing {
                let old_key = game_key_of(&self.library[idx].exe);
                let new_key = game_key_of(&exe);
                if old_key != new_key {
                    if let Some(cfg) = self.games.remove(&old_key) {
                        self.games.insert(new_key.clone(), cfg);
                    }
                }
                if let Some(entry) = self.library.get_mut(idx) {
                    entry.exe = exe;
                    if !name.trim().is_empty() {
                        entry.name = name;
                    }
                    entry.app_id = app_id;
                    entry.source = source.to_string();
                }
                self.select_library(idx);
                if old_key != new_key {
                    self.games.remove(&old_key);
                }
                self.dirty_cfg = true;
                return;
            }
            self.library.push(LibraryEntry {
                exe,
                name,
                app_id,
                source: source.to_string(),
                last_played: 0,
            });
            let idx = self.library.len() - 1;
            self.selected_game = Some(idx);
            if let Some(exe) = self.library.get(idx).map(|e| e.exe.clone()) {
                self.set_game(exe);
            }
            self.push_library();
            self.dirty_cfg = true;
            self.set_status("Added to your game library.");
        }

        fn add_game_dialog(&mut self) {
            if self.block_when_running("adding a game") {
                return;
            }
            if let Some(f) = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
            {
                let ident = texmod_host::gameinfo::identify(&f);
                let source = if ident.app_id.is_some() {
                    "steam"
                } else {
                    "local"
                };
                self.add_library(ident.name, f.display().to_string(), ident.app_id, source);
            }
        }

        /// Point the selected library entry at another executable (launchers,
        /// wrong auto-detected exe, moved installs).
        fn change_executable(&mut self) {
            if self.block_when_running("changing the executable") {
                return;
            }
            let Some(f) = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
            else {
                return;
            };
            let exe = normalize_exe(&f.display().to_string());
            let ident = texmod_host::gameinfo::identify(&f);
            let source = if ident.app_id.is_some() {
                "steam"
            } else {
                "local"
            };
            let Some(idx) = self.selected_game else {
                self.add_library(ident.name, exe, ident.app_id, source);
                return;
            };
            let old_key = game_key_of(&self.library[idx].exe);
            let new_key = game_key_of(&exe);
            if old_key != new_key {
                if let Some(cfg) = self.games.remove(&old_key) {
                    self.games.insert(new_key.clone(), cfg);
                }
            }
            if let Some(entry) = self.library.get_mut(idx) {
                entry.exe = exe;
                if entry.name.trim().is_empty() {
                    entry.name = ident.name;
                }
                entry.app_id = ident.app_id;
                entry.source = source.to_string();
            }
            self.game_icons.clear();
            self.select_library(idx);
            if old_key != new_key {
                self.games.remove(&old_key);
            }
        }

        fn remove_selected_game(&mut self) {
            if self.block_when_running("removing a game") {
                return;
            }
            let Some(idx) = self.selected_game.take() else {
                self.set_status("Select a game first.");
                return;
            };
            if idx >= self.library.len() {
                return;
            }
            let removed = self.library.remove(idx);
            self.game_icons.remove(&format!(
                "{}#{}",
                removed.exe.to_ascii_lowercase(),
                removed.app_id.unwrap_or(0)
            ));
            if self.library.is_empty() {
                if !self.game_key.is_empty() {
                    let key = std::mem::take(&mut self.game_key);
                    if self.packages_loaded {
                        let cfg = self.game_cfg();
                        self.games.insert(key, cfg);
                    }
                }
                self.cfg.game_exe.clear();
                self.packages.clear();
                self.push_game_state();
            } else {
                // Keep the removed game's packages, then switch to its neighbour.
                let next = idx.min(self.library.len() - 1);
                self.selected_game = Some(next);
                if let Some(exe) = self.library.get(next).map(|e| e.exe.clone()) {
                    self.set_game(exe);
                }
            }
            self.push_library();
            self.dirty_cfg = true;
            self.set_status("Removed from your game library.");
        }

        fn mark_played(&mut self) {
            let Some(idx) = self.selected_game else {
                return;
            };
            if let Some(entry) = self.library.get_mut(idx) {
                entry.last_played = now_secs();
            }
            self.dirty_cfg = true;
            self.push_library();
        }

        // --- Steam picker -----------------------------------------------------

        fn open_steam(&mut self) {
            if let Some(w) = &self.steam_window {
                let _ = w.show();
            }
            dark_title_bars();
            if self.steam.entries.is_none() && !self.steam.loading {
                self.start_steam_scan();
            }
            self.push_steam();
        }

        fn start_steam_scan(&mut self) {
            if self.steam.loading {
                return;
            }
            self.steam.loading = true;
            self.steam.entries = None;
            self.steam.selected = None;
            self.steam.exes.clear();
            self.steam.exes_loading = false;
            self.steam.exe_app = None;
            let tx = self.steam_tx.clone();
            std::thread::spawn(move || {
                let entries: Vec<SteamEntry> = texmod_host::steam::installed_games()
                    .into_iter()
                    .map(|g| {
                        let header = g.header_image();
                        SteamEntry {
                            app_id: g.app_id,
                            name: g.name,
                            install_dir: g.install_dir,
                            last_played: g.last_played,
                            header,
                        }
                    })
                    .collect();
                let _ = tx.send(SteamMsg::Scanned(entries));
            });
            self.push_steam();
        }

        fn push_steam(&mut self) {
            let Some(ui) = self.steam_window.as_ref().map(|w| w.clone_strong()) else {
                return;
            };
            ui.set_loading(self.steam.loading);
            let Some(entries) = self.steam.entries.clone() else {
                ui.set_rows(ModelRc::new(VecModel::from(Vec::<SteamRow>::new())));
                ui.set_note("".into());
                return;
            };
            let q = self.steam.search.to_lowercase();
            self.steam.view = entries
                .iter()
                .enumerate()
                .filter(|(_, e)| q.is_empty() || e.name.to_lowercase().contains(&q))
                .map(|(i, _)| i)
                .collect();
            if self
                .steam
                .selected
                .is_some_and(|s| s >= self.steam.view.len())
            {
                self.steam.selected = None;
                self.steam.exes.clear();
                self.steam.exes_loading = false;
                self.steam.exe_app = None;
            }
            let view = self.steam.view.clone();
            let mut rows = Vec::with_capacity(view.len());
            for &i in &view {
                let e = &entries[i];
                let (icon, has_icon) = self.artwork(e.header.as_deref());
                rows.push(SteamRow {
                    app_id: e.app_id as i32,
                    name: e.name.clone().into(),
                    icon,
                    has_icon,
                    initial: initial_of(&e.name).into(),
                    tint: tint_of(&e.name),
                });
            }
            ui.set_rows(ModelRc::new(VecModel::from(rows)));
            ui.set_note(
                if entries.is_empty() {
                    "Steam not found, or no games installed".to_string()
                } else {
                    format!(
                        "{} installed game{}",
                        entries.len(),
                        if entries.len() == 1 { "" } else { "s" }
                    )
                }
                .into(),
            );
            match self.steam.selected {
                Some(sel) => self.push_steam_details(&ui, sel),
                None => {
                    ui.set_selected(-1);
                    ui.set_detail_name("".into());
                    ui.set_detail_meta("".into());
                    ui.set_detail_folder("".into());
                    ui.set_in_library(false);
                    ui.set_exes(ModelRc::new(VecModel::from(Vec::<ExeRow>::new())));
                    ui.set_exes_loading(false);
                    ui.set_exe_index(0);
                }
            }
        }

        fn push_steam_details(&mut self, ui: &SteamWindow, sel: usize) {
            let Some(entries) = self.steam.entries.clone() else {
                return;
            };
            let Some(&idx) = self.steam.view.get(sel) else {
                return;
            };
            let e = &entries[idx];
            ui.set_selected(sel as i32);
            ui.set_detail_name(e.name.clone().into());
            ui.set_detail_meta(format!("App {}", e.app_id).into());
            ui.set_detail_folder(normalize_exe(&e.install_dir.to_string_lossy()).into());
            let exe_key_dir = exe_key(&e.install_dir.to_string_lossy());
            ui.set_in_library(
                self.library.iter().any(|l| {
                    l.app_id == Some(e.app_id) || exe_key(&l.exe).starts_with(&exe_key_dir)
                }),
            );
            let rows: Vec<ExeRow> = self
                .steam
                .exes
                .iter()
                .map(|x| ExeRow {
                    name: x.file_name().into(),
                    detail: x.summary().into(),
                })
                .collect();
            ui.set_exes_loading(self.steam.exes_loading);
            ui.set_exes(ModelRc::new(VecModel::from(rows)));
            ui.set_exe_index(self.steam.exe_index as i32);
        }

        fn select_steam(&mut self, sel: usize) {
            let Some(entries) = self.steam.entries.clone() else {
                return;
            };
            let Some(&idx) = self.steam.view.get(sel) else {
                return;
            };
            let entry = entries[idx].clone();
            self.steam.selected = Some(sel);
            self.steam.exes.clear();
            self.steam.exe_index = 0;
            self.steam.exe_app = Some(entry.app_id);
            self.steam.exes_loading = true;
            // Walking a large install folder can take a moment; do it off the UI
            // thread so selecting a game feels instant.
            let tx = self.steam_exe_tx.clone();
            std::thread::spawn(move || {
                let preferred = texmod_host::steam::launch_executables(entry.app_id);
                let exes = texmod_host::gameinfo::find_executables_preferred(
                    &entry.install_dir,
                    &entry.name,
                    &preferred,
                );
                let _ = tx.send(SteamExeMsg::Done(entry.app_id, exes));
            });
            self.push_steam();
        }

        fn pick_steam_exe(&mut self, i: i32) {
            if i < 0 {
                return;
            }
            self.steam.exe_index = i as usize;
            if let Some(ui) = self.steam_window.as_ref().map(|w| w.clone_strong()) {
                ui.set_exe_index(i);
                if let Some(sel) = self.steam.selected {
                    self.push_steam_details(&ui, sel);
                }
            }
        }

        fn add_steam_selected(&mut self) {
            if self.block_when_running("adding a game") {
                return;
            }
            let Some(sel) = self.steam.selected else {
                self.set_status("Pick a Steam game first.");
                return;
            };
            if self.steam.exes_loading {
                self.set_status("Still scanning this game's executables…");
                return;
            }
            let Some(entries) = self.steam.entries.clone() else {
                return;
            };
            let Some(&idx) = self.steam.view.get(sel) else {
                return;
            };
            let entry = entries[idx].clone();
            let Some(exe) = self
                .steam
                .exes
                .get(self.steam.exe_index)
                .map(|e| e.path.clone())
            else {
                self.set_status(
                    "No executable found in the install folder — add the game manually and use \
                     “Change executable…”.",
                );
                return;
            };
            self.add_library(
                entry.name.clone(),
                exe.display().to_string(),
                Some(entry.app_id),
                "steam",
            );
            if let Some(l) = self
                .library
                .iter_mut()
                .find(|l| exe_key(&l.exe) == exe_key(&exe.to_string_lossy()))
            {
                if l.last_played == 0 {
                    l.last_played = entry.last_played;
                }
            }
            self.push_library();
            if let Some(w) = &self.steam_window {
                let _ = w.hide();
            }
            self.set_status(format!("Added {} to your library.", entry.name));
        }

        fn set_steam_search(&mut self, q: String) {
            self.steam.search = q;
            self.steam.selected = None;
            self.steam.exes.clear();
            self.steam.exes_loading = false;
            self.steam.exe_app = None;
            self.push_steam();
        }

        fn proxy_status(&self) -> (bool, bool) {
            if let Some(dir) = self.game_dir() {
                let dll = dir.join("d3d9.dll");
                let bak = dir.join("d3d9.dll.texmod2-backup");
                return (dll.exists() && contains_marker(&dll), bak.exists());
            }
            (false, false)
        }
        fn foreign_d3d9(&self) -> bool {
            if let Some(dir) = self.game_dir() {
                let dll = dir.join("d3d9.dll");
                let bak = dir.join("d3d9.dll.texmod2-backup");
                return dll.exists() && !contains_marker(&dll) && !bak.exists();
            }
            false
        }

        // --- delivery ---------------------------------------------------------

        /// Proxy file names to try, most-specific first. The `_x64` name is the
        /// shipped 64-bit build; a custom x64 build may still be called
        /// `texmod_dx9.dll`, so every candidate is bitness-checked below.
        fn proxy_names(bitness: texmod_host::Bitness) -> &'static [&'static str] {
            match bitness {
                texmod_host::Bitness::X64 => &["texmod_dx9_x64.dll", "texmod_dx9.dll", "d3d9.dll"],
                _ => &["texmod_dx9.dll", "d3d9.dll"],
            }
        }

        fn resolve_proxy(&self, bitness: texmod_host::Bitness) -> Option<PathBuf> {
            let triple = texmod_host::injector::triple(bitness)?;
            if !self.cfg.proxy_path.is_empty() {
                let p = PathBuf::from(&self.cfg.proxy_path);
                if p.exists()
                    && dll_matches(&p, bitness)
                    && texmod_host::delivery::is_texmod_proxy(&p)
                {
                    return Some(p);
                }
            }
            if let Ok(Some(p)) = texmod_bundle::extract_proxy(
                &texmod_host::data_dir(),
                bitness == texmod_host::Bitness::X64,
            ) {
                if dll_matches(&p, bitness) && texmod_host::delivery::is_texmod_proxy(&p) {
                    return Some(p);
                }
            }
            // Next to the exe, then walk ancestors for the matching cargo output.
            let mut cands: Vec<PathBuf> = Vec::new();
            let mut bases: Vec<PathBuf> = Vec::new();
            if let Ok(exe) = std::env::current_exe() {
                if let Some(d) = exe.parent() {
                    bases.push(d.to_path_buf());
                }
            }
            if let Ok(cwd) = std::env::current_dir() {
                bases.push(cwd);
            }
            for base in &bases {
                // Prefer a release build over a debug build in the same tree:
                // debug proxies are much slower and can trip timing-sensitive
                // games.
                let mut cur = Some(base.as_path());
                for _ in 0..4 {
                    if let Some(c) = cur {
                        for prof in ["release", "debug"] {
                            cands.push(
                                c.join("target")
                                    .join(triple)
                                    .join(prof)
                                    .join("texmod_dx9.dll"),
                            );
                            cands.push(c.join(triple).join(prof).join("texmod_dx9.dll"));
                        }
                        cur = c.parent();
                    } else {
                        break;
                    }
                }
                for name in Self::proxy_names(bitness) {
                    cands.push(base.join(name));
                }
            }
            // Last resort: a bare name in the current directory.
            for name in Self::proxy_names(bitness) {
                cands.push(PathBuf::from(name));
            }
            let cwd = std::env::current_dir().unwrap_or_default();
            cands
                .into_iter()
                .find(|p| {
                    p.exists()
                        && dll_matches(p, bitness)
                        && texmod_host::delivery::is_texmod_proxy(p)
                })
                .map(|p| if p.is_absolute() { p } else { cwd.join(p) })
        }

        fn resolve_proxy_bytes(&self, bitness: texmod_host::Bitness) -> Option<Vec<u8>> {
            let embedded = texmod_bundle::proxy(bitness == texmod_host::Bitness::X64);
            if !embedded.is_empty()
                && texmod_host::pe::parse(embedded).is_some_and(|p| p.bitness == bitness)
                && texmod_host::identity::is_proxy_bytes(embedded)
            {
                return Some(embedded.to_vec());
            }
            let path = self.resolve_proxy(bitness)?;
            let bytes = std::fs::read(&path).ok()?;
            (texmod_host::pe::parse(&bytes).is_some_and(|p| p.bitness == bitness)
                && texmod_host::identity::is_proxy_bytes(&bytes))
            .then_some(bytes)
        }

        fn resolve_helper(&self, bitness: texmod_host::Bitness) -> Option<PathBuf> {
            if let Ok(Some(p)) = texmod_bundle::extract_injector(
                &texmod_host::data_dir(),
                bitness == texmod_host::Bitness::X64,
            ) {
                if dll_matches(&p, bitness) {
                    return Some(p);
                }
            }
            texmod_host::injector::find_helper(bitness)
        }

        fn install_proxy(&self, force: bool, proxy: &Path) -> Result<PathBuf, String> {
            let dir = self.game_dir().ok_or("Choose a game executable first.")?;
            let target = dir.join("d3d9.dll");
            let bak = dir.join("d3d9.dll.texmod2-backup");
            let foreign = target.exists() && !contains_marker(&target);
            if foreign && !force {
                return Err("A d3d9.dll already exists; use Install to back it up.".into());
            }
            if foreign {
                if bak.exists() {
                    return Err(
                        "d3d9.dll is not a TexMod2 file and a backup already exists; refusing to \
                         replace it."
                            .into(),
                    );
                }
                std::fs::rename(&target, &bak).map_err(|e| e.to_string())?;
            }
            let _ = texmod_host::delivery::remove_asi(&dir);
            std::fs::copy(proxy, &target).map_err(|e| e.to_string())?;
            Ok(target)
        }

        fn enabled_package_paths(&self) -> Vec<PathBuf> {
            self.packages
                .iter()
                .filter(|p| p.enabled && p.state == PackageState::Loaded)
                .map(|p| p.path.clone())
                .collect()
        }

        /// Install or uninstall permanently: one button, and only files carrying
        /// our marker (plus a backup we created) are ever removed.
        fn toggle_install(&mut self) {
            if self.installed_kind().is_some() {
                self.uninstall_files();
            } else {
                self.install_permanent();
            }
        }

        fn uninstall_files(&mut self) {
            if self.block_when_running("uninstalling") {
                return;
            }
            let Some(dir) = self.game_dir() else {
                self.set_status("Choose a game executable first.");
                return;
            };
            self.installed = false;
            self.dirty_cfg = true;
            match texmod_host::install::uninstall(&dir) {
                texmod_host::install::UninstallOutcome::Nothing => {
                    self.set_status("No TexMod2 files were installed; nothing was removed.");
                }
                texmod_host::install::UninstallOutcome::Removed {
                    restored_backup,
                    removed,
                    left_foreign,
                } => {
                    let mut msg = format!(
                        "Uninstalled TexMod2 ({}).{}",
                        removed.join(", "),
                        if restored_backup {
                            " The previous d3d9.dll was restored."
                        } else {
                            ""
                        }
                    );
                    if !left_foreign.is_empty() {
                        msg.push_str(&format!(
                            " Left untouched (not TexMod2 files): {}.",
                            left_foreign.join(", ")
                        ));
                    }
                    self.set_status(msg);
                }
                texmod_host::install::UninstallOutcome::Conflict(why) => {
                    self.installed = self.installed_kind().is_some();
                    self.set_status(why);
                }
            }
            self.push_game_state();
        }

        fn play(&mut self) {
            self.sync_launch_opts();
            if let Some(r) = self.running.get(&self.game_key) {
                self.set_status(format!(
                    "{} is already running — close it before launching again.",
                    r.label
                ));
                return;
            }
            let Some(exe) = self.resolve_game() else {
                self.set_status("Choose a game executable first.");
                return;
            };
            let dir = exe.parent().map(|d| d.to_path_buf()).unwrap();

            // A copy started outside the GUI would be a duplicate run; block it.
            if let Some(image) = exe.file_name().map(|n| n.to_string_lossy().to_string()) {
                if let Some(pid) = texmod_host::process::find_images(&image).first() {
                    self.set_status(format!(
                        "{image} is already running (pid {pid}) — close it before launching again."
                    ));
                    return;
                }
            }

            let compat = texmod_host::Compatibility::probe(&exe);
            self.log_line(&format!("game: {}", exe.display()));
            self.log_line(&format!("compat: {}", compat.summary()));
            let notes = compat.notes();
            for n in &notes {
                self.log_line(&format!("compat: {n}"));
            }
            if !compat.supports_dx9_backend() {
                self.set_status(format!(
                    "Unsupported game: {} ({}).",
                    notes.first().cloned().unwrap_or_default(),
                    compat.bitness.label()
                ));
                return;
            }
            let triple = texmod_host::injector::triple(compat.bitness).unwrap_or("matching");
            let Some(proxy) = self.resolve_proxy(compat.bitness) else {
                self.set_status(format!(
                    "No {} proxy DLL found — build texmod_dx9.dll for {triple}.",
                    compat.bitness.label()
                ));
                return;
            };
            self.log_line(&format!(
                "proxy: {} ({})",
                proxy.display(),
                compat.bitness.label()
            ));
            match self.resolve_helper(compat.bitness) {
                Some(helper) => self.log_line(&format!("injector: {}", helper.display())),
                None => self.log_line("injector: helper not found for this bitness"),
            }

            self.start_server();
            self.refresh_greeting();
            if let Err(e) = self.prepare_discovery(&dir) {
                self.set_status(e);
                return;
            }
            let args = self.launch_args();
            let launcher_exe = self.cfg.launcher_exe.trim().to_string();
            if !launcher_exe.is_empty() {
                let launcher = PathBuf::from(&launcher_exe);
                if !launcher.is_file() {
                    self.set_status(format!("Launcher not found: {launcher_exe}"));
                    return;
                }
                let _ = texmod_host::delivery::deactivate_other(&dir, texmod_host::Method::Inject);
                let os_args: Vec<std::ffi::OsString> =
                    args.iter().map(std::ffi::OsString::from).collect();
                let helper = self.resolve_helper(compat.bitness);
                match texmod_host::injector::launch_via_launcher(
                    &launcher,
                    &exe,
                    &os_args,
                    &proxy,
                    helper.as_deref(),
                ) {
                    Ok(inj) => {
                        self.record_used("inject");
                        self.mark_played();
                        let label = exe.display().to_string();
                        self.log_line(&format!(
                            "launch: {label} through launcher {} (pid {})",
                            launcher.display(),
                            inj.pid
                        ));
                        self.set_status(format!(
                            "Launched {} and injected into {} (pid {}).",
                            launcher.display(),
                            exe.display(),
                            inj.pid
                        ));
                        let texmod_host::injector::Injected { pid, mut child, .. } = inj;
                        let run_key = self.game_key.clone();
                        let gen = next_launch_gen(&run_key);
                        // The helper reports a Windows pid; on Linux the game is a
                        // Wine process, so let Force stop/exit checks match it by image.
                        self.start_running(
                            run_key.clone(),
                            label.clone(),
                            if cfg!(windows) { Some(pid) } else { None },
                        );
                        watch_game_exit(
                            gen,
                            label,
                            log_marks(&self.proxy_logs(&dir)),
                            self.bg_tx.clone(),
                            self.run_tx.clone(),
                            run_key,
                            move || Waited {
                                code: child.wait().ok().and_then(|s| s.code()),
                                note: None,
                            },
                        );
                    }
                    Err(e) => {
                        self.log_line(&format!("launcher inject failed: {e}"));
                        self.set_status(format!("Launcher injection failed: {e}"));
                    }
                }
                return;
            }
            let launch_via_steam = self.cfg.launch_via_steam;
            let steam = if launch_via_steam {
                texmod_host::steam::detect(&exe)
            } else {
                None
            };
            if launch_via_steam {
                match &steam {
                    Some(app) => self.log_line(&format!("steam: {}", app.describe())),
                    None => self.log_line(
                        "steam: no Steam install/app id found for this executable; launching it directly",
                    ),
                }
            }
            if !args.is_empty() {
                self.log_line(&format!("args: {}", args.join(" ")));
            }
            if self.installed_kind().is_some() {
                self.log_line(
                    "launch: portable TexMod2 is installed in the game folder; launching without session injection",
                );
                self.mark_played();
                self.spawn_ephemeral(steam.as_ref(), &exe, &dir, None, &args);
                self.set_status(format!(
                    "Launched {} (installed portable TexMod2 applies the packages).",
                    exe.display()
                ));
                return;
            }
            let delivery = texmod_host::Delivery::parse(&self.cfg.delivery);
            let plan = texmod_host::delivery::plan(&dir, delivery, self.cfg.asi_override);
            let auto = delivery == texmod_host::Delivery::Auto;
            let prereq = texmod_host::Prerequisites {
                proxy: Some(proxy.as_path()),
                helper: self.resolve_helper(compat.bitness).is_some(),
            };
            self.log_line(&format!("delivery: {}", plan.describe()));
            if let Err(e) = texmod_host::delivery::validate(&plan, &dir, &prereq) {
                if auto {
                    self.fallback_from(
                        steam.as_ref(),
                        &exe,
                        &dir,
                        &proxy,
                        &args,
                        plan.method,
                        format!("{}: {e}", plan.describe()),
                    );
                } else {
                    self.set_status(format!("{}: {e}", plan.describe()));
                }
                return;
            }
            let method = plan.method;
            if steam.is_some() && method == texmod_host::Method::Inject {
                if !auto {
                    self.set_status(
                        "Steam starts the game itself, so Inject cannot run before it. Choose \
                         Drop-in (or ASI) delivery, or untick \"Launch through Steam\".",
                    );
                    return;
                }
                self.log_line(
                    "delivery: Steam starts the game itself, so it cannot be pre-injected; \
                     trying the next delivery method",
                );
                self.fallback_from(
                    steam.as_ref(),
                    &exe,
                    &dir,
                    &proxy,
                    &args,
                    texmod_host::Method::Inject,
                    "Steam starts the game itself".into(),
                );
                return;
            }
            let note = notes.join(" | ");
            // A Steamworks game started directly gets its app id from the
            // environment (the injector sets `SteamAppId`/`SteamGameId`), but many
            // still insist on being started by the client. Say so before the
            // launch: a game that quits during startup is otherwise
            // indistinguishable from a TexMod2 failure.
            if method == texmod_host::Method::Inject && steam.is_none() {
                if let Some(app) = texmod_host::steam::detect(&exe) {
                    self.log_line(&format!(
                        "delivery: {} is Steam app {} — starting it directly; enable \"Launch \
                         through Steam\" if it quits during startup",
                        exe.display(),
                        app.app_id
                    ));
                }
            }
            match method {
                texmod_host::Method::Asi => {
                    match self.launch_ephemeral(
                        steam.as_ref(),
                        &exe,
                        &dir,
                        &proxy,
                        texmod_host::Method::Asi,
                        &args,
                    ) {
                        Ok(()) => {
                            self.record_used("asi");
                            self.mark_played();
                            self.after_launch(&exe, &note);
                        }
                        Err(e) if auto => self.fallback_from(
                            steam.as_ref(),
                            &exe,
                            &dir,
                            &proxy,
                            &args,
                            texmod_host::Method::Asi,
                            format!("ASI failed ({e})"),
                        ),
                        Err(e) => self.set_status(format!("ASI failed: {e}")),
                    }
                }
                texmod_host::Method::Inject => {
                    // Remove the other methods' artifacts so exactly one TexMod2
                    // module can enter the process (a leftover drop-in d3d9.dll
                    // would otherwise claim the instance first and leave the
                    // injected module passive).
                    let _ =
                        texmod_host::delivery::deactivate_other(&dir, texmod_host::Method::Inject);
                    let os_args: Vec<std::ffi::OsString> =
                        args.iter().map(std::ffi::OsString::from).collect();
                    let helper = self.resolve_helper(compat.bitness);
                    match texmod_host::injector::launch_injected_with_helper(
                        &exe,
                        &os_args,
                        &proxy,
                        helper.as_deref(),
                    ) {
                        Ok(inj) => {
                            self.record_used("inject");
                            self.mark_played();
                            let label = exe.display().to_string();
                            self.log_line(&format!("launch: {label} via inject (pid {})", inj.pid));
                            self.set_status(format!(
                                "Injected into {} (pid {}).{}",
                                exe.display(),
                                inj.pid,
                                if note.is_empty() {
                                    String::new()
                                } else {
                                    format!(" {note}")
                                }
                            ));
                            let texmod_host::injector::Injected { pid, mut child, .. } = inj;
                            let marks = log_marks(&self.proxy_logs(&dir));
                            let run_key = self.game_key.clone();
                            let gen = next_launch_gen(&run_key);
                            self.start_running(
                                run_key.clone(),
                                label.clone(),
                                if cfg!(windows) { Some(pid) } else { None },
                            );
                            watch_game_exit(
                                gen,
                                label,
                                marks,
                                self.bg_tx.clone(),
                                self.run_tx.clone(),
                                run_key,
                                move || Waited {
                                    code: child.wait().ok().and_then(|s| s.code()),
                                    note: None,
                                },
                            );
                        }
                        Err(e) if auto => self.fallback_from(
                            steam.as_ref(),
                            &exe,
                            &dir,
                            &proxy,
                            &args,
                            texmod_host::Method::Inject,
                            format!("Injection failed ({e})"),
                        ),
                        Err(e) => {
                            self.log_line(&format!("inject failed: {e}"));
                            self.set_status(format!("Injection failed: {e}"))
                        }
                    }
                }
                texmod_host::Method::DropIn => {
                    match self.launch_ephemeral(
                        steam.as_ref(),
                        &exe,
                        &dir,
                        &proxy,
                        texmod_host::Method::DropIn,
                        &args,
                    ) {
                        Ok(()) => {
                            self.record_used("dropin");
                            self.mark_played();
                            self.after_launch(&exe, &note);
                        }
                        Err(e) => self.set_status(e),
                    }
                }
            }
        }

        fn after_launch(&mut self, exe: &Path, note: &str) {
            if !note.is_empty() {
                self.set_status(format!("Launched {}. {note}", exe.display()));
            }
        }

        fn launch_ephemeral(
            &mut self,
            steam: Option<&texmod_host::SteamApp>,
            exe: &Path,
            dir: &Path,
            proxy: &Path,
            method: texmod_host::Method,
            args: &[String],
        ) -> Result<(), String> {
            texmod_host::delivery::deactivate_other(dir, method).map_err(|e| e.to_string())?;
            let cleanup = if method == texmod_host::Method::Asi {
                let had = dir.join(texmod_host::delivery::ASI_FILE).exists();
                texmod_host::delivery::install_asi(dir, proxy).map_err(|e| e.to_string())?;
                (!had).then(|| Cleanup::RemoveAsi(dir.to_path_buf()))
            } else {
                let dll = dir.join(texmod_host::delivery::PROXY_FILE);
                let had = dll.exists() && contains_marker(&dll);
                self.install_proxy(false, proxy)?;
                (!had).then(|| Cleanup::RestoreProxy(dir.to_path_buf()))
            };
            self.spawn_ephemeral(steam, exe, dir, cleanup, args);
            Ok(())
        }

        /// Auto's fallback chain: `Inject > ASI (real loader only) > DropIn`.
        /// `failed` is the method that could not run; the drop-in proxy is the
        /// final step and is always attempted so a launch still happens.
        #[allow(clippy::too_many_arguments)]
        fn fallback_from(
            &mut self,
            steam: Option<&texmod_host::SteamApp>,
            exe: &Path,
            dir: &Path,
            proxy: &Path,
            args: &[String],
            failed: texmod_host::Method,
            mut why: String,
        ) {
            if let Some(next) = texmod_host::next_auto_method(dir, failed, self.cfg.asi_override) {
                self.log_line(&format!(
                    "delivery: auto fallback to {}: {why}",
                    next.as_str()
                ));
                if let Err(e) = self.launch_ephemeral(steam, exe, dir, proxy, next, args) {
                    why = format!("{why}; {} also failed ({e})", next.as_str());
                } else {
                    self.record_used(next.as_str());
                    self.mark_played();
                    self.set_status(format!("{why}; used {} instead.", next.label()));
                    return;
                }
            }
            self.log_line(&format!("delivery: auto fallback to dropin: {why}"));
            match self.launch_ephemeral(steam, exe, dir, proxy, texmod_host::Method::DropIn, args) {
                Ok(()) => {
                    self.record_used("dropin");
                    self.mark_played();
                    self.set_status(format!("{why}; used the drop-in proxy instead."));
                }
                Err(e) => self.set_status(format!("{why}; drop-in also failed: {e}")),
            }
        }

        /// Start the game (directly or through Steam) and watch it in the
        /// background. Steam launches give us `steam.exe` as the child, so the
        /// game itself is followed by image name.
        fn spawn_ephemeral(
            &mut self,
            steam: Option<&texmod_host::SteamApp>,
            exe: &Path,
            dir: &Path,
            mut cleanup: Option<Cleanup>,
            args: &[String],
        ) {
            let label = exe.display().to_string();
            let marks = log_marks(&self.proxy_logs(dir));
            let os_args: Vec<std::ffi::OsString> =
                args.iter().map(std::ffi::OsString::from).collect();
            #[cfg(windows)]
            let direct_launch = || {
                std::process::Command::new(exe)
                    .args(&os_args)
                    .current_dir(dir)
                    .env(texmod_host::DATA_DIR_ENV, texmod_host::data_dir())
                    .spawn()
                    .map(|child| (child, label.clone()))
            };
            #[cfg(not(windows))]
            let direct_launch = || {
                texmod_host::proton::launch(exe, &os_args)
                    .map(|child| (child, format!("{label} via Proton")))
            };
            let spawned = match steam {
                Some(app) => texmod_host::steam::launch(app, &os_args)
                    .map(|child| (child, format!("{label} via Steam (app {})", app.app_id))),
                None => direct_launch(),
            };
            let (child, label) = match spawned {
                Ok(v) => v,
                Err(e) => {
                    if let Some(c) = cleanup.take() {
                        c.run();
                    }
                    self.set_status(format!("Launch failed: {e}"));
                    return;
                }
            };
            self.log_line(&format!("launch: {label}"));
            self.set_status(format!("Launched {label}."));
            let run_key = self.game_key.clone();
            let gen = next_launch_gen(&run_key);
            let launched_pid = if steam.is_none() && cfg!(windows) {
                Some(child.id())
            } else {
                None
            };
            if cleanup.is_some() {
                self.temporary_install.insert(run_key.clone());
            }
            self.start_running(run_key.clone(), label.clone(), launched_pid);
            queue_cleanup(&run_key, cleanup);
            if steam.is_some() {
                let image = exe
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let game_dir = dir.to_path_buf();
                // Games that were already running must not be mistaken for the
                // one Steam is about to start.
                let before = texmod_host::process::find_images_in_dir(&game_dir);
                let watch_key = run_key.clone();
                watch_game_exit(
                    gen,
                    label,
                    marks,
                    self.bg_tx.clone(),
                    self.run_tx.clone(),
                    run_key,
                    move || {
                        // `steam.exe` returns as soon as it hands the launch over.
                        drop(child);
                        // Follow any new process under the install folder, not
                        // just the configured stub: Steam may start hl2.exe,
                        // hl2mp.exe or a different renderer executable.
                        match texmod_host::process::wait_for_new_process_in_dir(
                            &game_dir,
                            &before,
                            std::time::Duration::from_secs(90),
                            || is_current_launch(&watch_key, gen),
                        ) {
                            Some(pid) => {
                                host_log(&format!(
                                    "steam: {image} install started a process (pid {pid})"
                                ));
                                Waited {
                                    code: texmod_host::process::wait_for_exit(pid)
                                        .map(|c| c as i32),
                                    note: None,
                                }
                            }
                            None => Waited {
                                code: None,
                                note: Some(
                                    "Steam did not start a process in the game folder".into(),
                                ),
                            },
                        }
                    },
                );
            } else {
                let mut child = child;
                watch_game_exit(
                    gen,
                    label,
                    marks,
                    self.bg_tx.clone(),
                    self.run_tx.clone(),
                    run_key,
                    move || Waited {
                        code: child.wait().ok().and_then(|s| s.code()),
                        note: None,
                    },
                );
            }
        }

        fn install_permanent(&mut self) {
            if self.block_when_running("installing") {
                return;
            }
            let Some(exe) = self.resolve_game() else {
                self.set_status("Choose a game executable first.");
                return;
            };
            let Some(dir) = self.game_dir() else {
                self.set_status("Choose a game executable first.");
                return;
            };
            let game_name = self
                .selected_game
                .and_then(|i| self.library.get(i))
                .map(display_name)
                .unwrap_or_else(|| exe_stem(&self.cfg.game_exe));
            // Ask first: everything below (PE probing, ASI-loader scanning, package
            // comparison) can take seconds on large installs and must not delay the dialog.
            let answer = rfd::MessageDialog::new()
                .set_title("Install TexMod2 (portable)")
                .set_description(format!(
                    "Install TexMod2 into {game_name}?\n\n\
                     This makes the mod install PORTABLE: TexMod2 writes its proxy and a \
                     texmod2.portable.json config into the game folder, so the game applies \
                     your enabled .tpf packages by itself. You will no longer need this app \
                     to play or to pass the game on.\n\n\
                     Portable mode disables the in-game overlay, hotkeys, texture capture \
                     and editing - it only applies packages. Come back to this app to change \
                     mods or uninstall."
                ))
                .set_buttons(rfd::MessageButtons::YesNo)
                .show();
            if answer != rfd::MessageDialogResult::Yes {
                self.set_status("Install cancelled.");
                return;
            }
            if let Some(image) = exe.file_name().map(|n| n.to_string_lossy().to_string()) {
                if let Some(pid) = texmod_host::process::find_images(&image).first() {
                    self.set_status(format!(
                        "{image} is already running (pid {pid}) - close it before installing."
                    ));
                    return;
                }
            }
            let compat = texmod_host::Compatibility::probe(&exe);
            self.log_line(&format!("game: {}", exe.display()));
            self.log_line(&format!("compat: {}", compat.summary()));
            if !compat.supports_dx9_backend() {
                self.set_status(format!("Unsupported game: {}.", compat.bitness.label()));
                return;
            }
            let triple = texmod_host::injector::triple(compat.bitness).unwrap_or("matching");
            let Some(proxy_bytes) = self.resolve_proxy_bytes(compat.bitness) else {
                self.set_status(format!(
                    "No {} TexMod2 proxy found - build texmod_dx9.dll for {triple}.",
                    compat.bitness.label()
                ));
                return;
            };
            let delivery = texmod_host::Delivery::parse(&self.cfg.delivery);
            let plan = texmod_host::delivery::plan_install(&dir, delivery, self.cfg.asi_override);
            self.log_line(&format!("install: {}", plan.describe()));
            if let Some(why) = &plan.blocker {
                self.set_status(format!("{}: {why}", plan.describe()));
                return;
            }
            let kind = match plan.method {
                texmod_host::Method::Asi => texmod_host::install::InstallKind::Asi,
                texmod_host::Method::DropIn => texmod_host::install::InstallKind::Dll,
                texmod_host::Method::Inject => {
                    self.set_status(
                        "Injection writes no files - choose ASI or Drop-in for Install.",
                    );
                    return;
                }
            };
            let package_paths = self.enabled_package_paths();
            let package_plan = texmod_host::install::plan_packages(&dir, &package_paths);
            let copy_needed = package_plan
                .iter()
                .filter(|p| p.state == texmod_host::install::PackageState::ToCopy)
                .count();
            let mut copy_packages = false;
            if copy_needed > 0 {
                let answer = rfd::MessageDialog::new()
                    .set_title("Copy packages?")
                    .set_description(format!(
                        "Copy {copy_needed} enabled .tpf package(s) into the game folder \
                         (texmod2/packages)?\n\nThe portable install needs them there to \
                         apply the mods without TexMod2. Existing different files are never \
                         overwritten."
                    ))
                    .set_buttons(rfd::MessageButtons::YesNo)
                    .show();
                copy_packages = answer == rfd::MessageDialogResult::Yes;
            }
            match texmod_host::install::execute_install(
                &dir,
                kind,
                &proxy_bytes,
                &package_plan,
                copy_packages,
            ) {
                Ok(out) => {
                    self.record_used(if kind == texmod_host::install::InstallKind::Asi {
                        "asi"
                    } else {
                        "dropin"
                    });
                    self.installed = true;
                    self.log_line(&format!(
                        "install: wrote {} and config {} ({} copied, {} skipped)",
                        out.target.display(),
                        out.config.display(),
                        out.copied,
                        out.skipped.len()
                    ));
                    let mut msg = format!(
                        "Installed {} (portable). {} package(s) copied.",
                        out.target.display(),
                        out.copied
                    );
                    if out.backed_up {
                        msg.push_str(" Existing d3d9.dll backed up.");
                    }
                    if !out.skipped.is_empty() {
                        msg.push_str(&format!(" Skipped: {}.", out.skipped.join("; ")));
                    }
                    self.set_status(msg);
                }
                Err(e) => self.set_status(format!("Install failed: {e}")),
            }
            self.push_game_state();
        }

        fn record_used(&mut self, m: &str) {
            self.cfg.last_used = m.to_string();
            self.dirty_cfg = true;
            if let Some(ui) = self.ui.upgrade() {
                ui.set_last_used(m.into());
            }
        }

        // --- build ------------------------------------------------------------

        fn load_project(&mut self) {
            if self.cfg_out_dir_build_empty() {
                return;
            }
            let dir = Path::new(&self.build_dir()).to_path_buf();
            let use_manifest = self.use_manifest() && self.manifest().is_some();
            self.project_load_gen = self.project_load_gen.wrapping_add(1);
            let load_gen = self.project_load_gen;
            self.build_loading = true;
            self.build_progress = "Scanning folder…".into();
            self.project = None;
            self.project_rows.clear();
            self.project_imgs.clear();
            self.push_build_state();
            self.push_project_rows();
            let tx = self.project_load_tx.clone();
            std::thread::spawn(move || {
                let result = if use_manifest {
                    project::Project::open(&dir)
                } else {
                    project::Project::from_folder(&dir)
                };
                let p = match result {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = tx.send(ProjectMsg::Err(load_gen, e.to_string()));
                        return;
                    }
                };
                let formats = read_formats(&dir);
                let mut rows = Vec::with_capacity(p.entries.len());
                for e in &p.entries {
                    let abs = resolve_rel(&dir, &e.path);
                    let mut size = 0u64;
                    let mut dims = "—".to_string();
                    let mut fmt = "—".to_string();
                    let mut missing = false;
                    match texmod_core::convert::inspect_path(&abs) {
                        Ok(info) => {
                            size = std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0);
                            dims = format!("{}x{}", info.width, info.height);
                            fmt = info.format;
                        }
                        Err(_) => missing = true,
                    }
                    let warn = match formats.get(&e.hash) {
                        Some(orig) if !fmt.eq_ignore_ascii_case(orig) => {
                            format!("{fmt} (was {orig})")
                        }
                        _ => String::new(),
                    };
                    rows.push(ProjectRowData {
                        hash: e.hash,
                        name: file_stem_of(&e.path),
                        ext: ext_of(&e.path),
                        hex: format!("0x{:08X}", e.hash),
                        size: human_size(size),
                        dims,
                        fmt,
                        warn,
                        missing,
                    });
                }
                let dups = p.duplicate_hashes().len();
                let missing = p.missing_files().len();
                let dup_files = texmod_core::def::duplicate_hash_files(&dir)
                    .map(|d| d.len())
                    .unwrap_or(0);
                let _ = tx.send(ProjectMsg::Loaded(Box::new(ProjectLoaded {
                    gen: load_gen,
                    project: p,
                    rows,
                    dups,
                    missing,
                    dup_files,
                })));
            });
        }

        fn adopt_project(&mut self, loaded: ProjectLoaded) {
            self.project = Some(loaded.project);
            self.project_dups = loaded.dups;
            self.project_missing = loaded.missing;
            self.project_dup_files = loaded.dup_files;
            self.project_rows = loaded
                .rows
                .into_iter()
                .map(|r| ProjRow {
                    hash: r.hash as i32,
                    name: r.name.into(),
                    ext: r.ext.into(),
                    hex: r.hex.into(),
                    size: r.size.into(),
                    dims: r.dims.into(),
                    fmt: r.fmt.into(),
                    warn: r.warn.into(),
                    missing: r.missing,
                    image: self.project_imgs.get(&r.hash).cloned().unwrap_or_default(),
                })
                .collect();
            self.build_loading = false;
            self.build_progress = String::new();
            self.project_gen = self.project_gen.wrapping_add(1);
            let gen = self.project_gen;
            let entries: Vec<(u32, PathBuf)> = self
                .project
                .as_ref()
                .map(|p| {
                    p.entries
                        .iter()
                        .filter(|e| !self.project_imgs.contains_key(&e.hash))
                        .map(|e| (e.hash, resolve_rel(&p.dir, &e.path)))
                        .collect()
                })
                .unwrap_or_default();
            self.project_thumb_total = entries.len();
            self.project_thumb_done = 0;
            self.project_loading = !entries.is_empty();
            self.project_progress = if self.project_loading {
                format!("Loading previews… 0/{}", entries.len())
            } else {
                String::new()
            };
            if !entries.is_empty() {
                let tx = self.thumb_tx.clone();
                let thumb_max = if entries.len() > 300 {
                    64
                } else if entries.len() > 120 {
                    96
                } else {
                    160
                };
                std::thread::spawn(move || {
                    for (hash, path) in entries {
                        let thumb = texmod_core::convert::load_thumbnail(&path, thumb_max)
                            .unwrap_or(texmod_core::convert::TextureImage {
                                width: 0,
                                height: 0,
                                rgba: Vec::new(),
                            });
                        if tx
                            .send(ProjThumb {
                                gen,
                                hash,
                                width: thumb.width,
                                height: thumb.height,
                                rgba: thumb.rgba,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                });
            }
            self.push_build_state();
            self.push_project_rows();
            self.set_status(format!(
                "Loaded project ({} textures).",
                self.project_rows.len()
            ));
        }

        /// Show a modal summary of a detected `.def`/`.log` instead of silently
        /// choosing it. Users need to know which names the package will contain.
        fn ask_about_manifest(&mut self, dir: PathBuf) {
            let Some(manifest) = project::Project::detected_manifest(&dir) else {
                self.use_manifest_v = false;
                self.manifest_v = None;
                self.pending_build_dir = Some(dir);
                self.load_project();
                return;
            };
            let name = file_name(&manifest);
            let detail = match std::fs::read_to_string(&manifest) {
                Ok(text) => match def::parse(&text) {
                    Ok(entries) => {
                        let sample = entries
                            .iter()
                            .take(3)
                            .map(|e| format!("{} (0x{:08X})", e.path, e.hash))
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "Found {name} with {} hash mapping(s).\n\nUse it to keep the names in the \
                             manifest (renaming files is safe). Ignore it to rebuild the hash list \
                             from the NAME_0xHASH.ext filenames in this folder.\n\nFirst entries: {}",
                            entries.len(),
                            if sample.is_empty() { "—".into() } else { sample }
                        )
                    }
                    Err(e) => format!("Found {name}, but it is invalid: {e}"),
                },
                Err(e) => format!("Found {name}, but it could not be read: {e}"),
            };
            self.pending_build_dir = Some(dir);
            self.manifest_v = Some(manifest);
            self.use_manifest_v = true;
            // Load immediately so picking a folder always does something; the
            // popup only asks whether to keep the manifest or rebuild the list
            // from filenames.
            self.load_project();
            if let Some(w) = &self.manifest_window {
                w.set_heading(format!("Manifest found: {name}").into());
                w.set_detail(detail.into());
                let _ = w.show();
            }
            dark_title_bars();
        }

        fn resolve_manifest(&mut self, use_it: bool) {
            if let Some(w) = &self.manifest_window {
                let _ = w.hide();
            }
            let Some(dir) = self.pending_build_dir.take() else {
                return;
            };
            self.use_manifest_v = use_it;
            if use_it && self.manifest_v.as_ref().map_or(true, |m| !m.is_file()) {
                self.manifest_v = project::Project::detected_manifest(&dir);
            }
            self.load_project();
        }

        fn cancel_manifest(&mut self) {
            if let Some(w) = &self.manifest_window {
                let _ = w.hide();
            }
            self.pending_build_dir = None;
            self.set_status("Kept the detected manifest.");
        }

        // Accessors that avoid borrowing self mutably in callbacks.
        fn build_dir(&self) -> String {
            self.build_dir_v.clone()
        }
        fn manifest(&self) -> Option<PathBuf> {
            self.manifest_v.clone()
        }
        fn use_manifest(&self) -> bool {
            self.use_manifest_v
        }
        fn cfg_out_dir_build_empty(&self) -> bool {
            self.build_dir_v.is_empty()
        }

        // --- explorer ---------------------------------------------------------

        fn push_build_state(&self) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_build_dir(self.build_dir_v.clone().into());
                ui.set_build_manifest(
                    self.manifest_v
                        .as_ref()
                        .and_then(|m| m.file_name())
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string()
                        .into(),
                );
                ui.set_build_use_manifest(self.use_manifest_v);
                ui.set_build_out(self.build_out_v.clone().into());
                ui.set_build_comment(self.build_comment_v.clone().into());
                ui.set_build_compress(self.cfg.build_compress);
                ui.set_build_mipmaps(self.cfg.build_mipmaps);
                ui.set_build_loading(self.build_loading);
                ui.set_build_progress(self.build_progress.clone().into());
                let valid = self
                    .project
                    .as_ref()
                    .map(|p| !p.entries.is_empty())
                    .unwrap_or(false);
                ui.set_build_valid(valid);
                let preview = if self.build_loading {
                    self.build_progress.clone()
                } else if self.build_dir_v.is_empty() {
                    "No folder selected.".to_string()
                } else {
                    match &self.project {
                        Some(p) if p.entries.is_empty() => {
                            "No hash-named textures found (need NAME_0xHASH.ext).".into()
                        }
                        Some(p) => {
                            let src = if self.use_manifest_v && self.manifest_v.is_some() {
                                "manifest"
                            } else {
                                "filenames"
                            };
                            let dups = self.project_dups;
                            let missing = self.project_missing;
                            let dup_files = self.project_dup_files;
                            let mut s = format!("{} textures (from {src})", p.entries.len());
                            if dups > 0 {
                                s.push_str(&format!(", {dups} duplicate"));
                            }
                            if dup_files > 0 {
                                s.push_str(&format!(
                                    ", {dup_files} hash(es) claimed by multiple files"
                                ));
                            }
                            if missing > 0 {
                                s.push_str(&format!(", {missing} missing"));
                            }
                            s.push('.');
                            s
                        }
                        None => "Folder could not be read.".into(),
                    }
                };
                ui.set_build_preview(preview.into());
            }
        }

        fn push_project_rows(&mut self) {
            let Some(e) = &self.explorer else { return };
            let q = self.explorer_search.to_ascii_lowercase();
            let rows: Vec<ProjRow> = self
                .project_rows
                .iter()
                .filter(|r| {
                    q.is_empty()
                        || r.hex.to_ascii_lowercase().contains(&q)
                        || r.name.to_ascii_lowercase().contains(&q)
                        || r.ext.to_ascii_lowercase().contains(&q)
                        || r.dims.to_ascii_lowercase().contains(&q)
                        || r.fmt.to_ascii_lowercase().contains(&q)
                })
                .cloned()
                .collect();
            let mut grid = Vec::new();
            for start in (0..rows.len()).step_by(5) {
                let mut indices = Vec::with_capacity(5);
                for k in 0..5 {
                    let idx = start + k;
                    indices.push(if idx < rows.len() { idx as i32 } else { -1 });
                }
                grid.push(GridRow {
                    indices: ModelRc::new(VecModel::from(indices)),
                });
            }
            let view_hashes: Vec<u32> = rows.iter().map(|r| r.hash as u32).collect();
            e.set_rows(ModelRc::new(VecModel::from(rows)));
            self.project_view_hashes = view_hashes;
            e.set_grid_rows(ModelRc::new(VecModel::from(grid)));
            e.set_view(self.explorer_view_v);
            e.set_loading(self.project_loading);
            e.set_progress(self.project_progress.clone().into());
        }

        fn select_project_row(&mut self, i: usize) {
            let Some(&hash) = self.project_view_hashes.get(i) else {
                return;
            };
            self.explorer_sel_hash = Some(hash);
            if let Some(e) = &self.explorer {
                e.set_sel(i as i32);
                e.set_sel_name(
                    self.project_rows
                        .iter()
                        .find(|r| r.hash == hash as i32)
                        .map(|r| r.name.clone())
                        .unwrap_or_default(),
                );
                e.set_sel_hash(format!("0x{hash:08X}").into());
            }
            self.load_cached_original(hash);
            self.push_explorer_comparison();
            if !self.orig_thumbs.contains_key(&hash) {
                if let Some(s) = &self.server {
                    let exe = Path::new(&self.cfg.game_exe)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    s.broadcast_to_exe(&exe, ServerMessage::RequestOriginalThumbnail { hash });
                }
            }
        }

        fn load_cached_original(&mut self, hash: u32) {
            if self.orig_thumbs.contains_key(&hash) {
                return;
            }
            let path = cache_path_for_game(&self.cfg.game_exe, hash);
            if let Ok(t) = texmod_core::convert::load_thumbnail(&path, 160) {
                if let Some(img) = rgba_image(&t.rgba, t.width, t.height) {
                    self.orig_thumbs.insert(hash, img);
                }
            }
        }

        fn push_explorer_comparison(&mut self) {
            let Some(hash) = self.explorer_sel_hash else {
                if let Some(e) = &self.explorer {
                    e.set_has_original(false);
                    e.set_original_status("Select a texture to compare.".into());
                }
                return;
            };
            self.load_cached_original(hash);
            let Some(e) = &self.explorer else { return };
            match self.orig_thumbs.get(&hash) {
                Some(img) => {
                    e.set_original_preview(img.clone());
                    e.set_has_original(true);
                    e.set_original_status(format!("Original in game · 0x{hash:08X}").into());
                }
                None => {
                    e.set_has_original(false);
                    e.set_original_status(
                        format!(
                            "Original 0x{hash:08X} is not cached. Enable \"Cache originals\" in Logging and launch the game once with no packages loaded."
                        )
                        .into(),
                    );
                }
            }
        }

        fn save_project_original(&mut self) {
            let Some(hash) = self.explorer_sel_hash else {
                self.set_status("Select a texture first.");
                return;
            };
            let src = cache_path_for_game(&self.cfg.game_exe, hash);
            if src.is_file() && !self.cfg.out_dir.is_empty() {
                let dir = PathBuf::from(&self.cfg.out_dir);
                let dest = dir.join(format!("original_0x{hash:08X}.dds"));
                if std::fs::create_dir_all(&dir).is_ok() && std::fs::copy(&src, &dest).is_ok() {
                    self.set_status(format!("Saved original to {}", dest.display()));
                    return;
                }
            }
            if let Some(server) = &self.server {
                let exe = Path::new(&self.cfg.game_exe)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                server.broadcast_to_exe(
                    &exe,
                    ServerMessage::SaveTexture {
                        hash,
                        format: self.cfg.format.clone(),
                        dir: self.cfg.out_dir.clone(),
                        name: format!("original_0x{hash:08X}"),
                    },
                );
                self.set_status(format!("Saving original 0x{hash:08X}…"));
            }
        }

        fn refresh_project_row(&mut self, hash: u32) {
            let Some(p) = &self.project else { return };
            let Some(entry) = p.entries.iter().find(|e| e.hash == hash) else {
                return;
            };
            let abs = resolve_rel(&p.dir, &entry.path);
            let (size, dims, fmt, missing) = match texmod_core::convert::inspect_path(&abs) {
                Ok(info) => (
                    std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0),
                    format!("{}x{}", info.width, info.height),
                    info.format,
                    false,
                ),
                Err(_) => (0, "—".into(), "—".into(), true),
            };
            let formats = read_formats(&p.dir);
            let warn = match formats.get(&hash) {
                Some(orig) if !fmt.eq_ignore_ascii_case(orig) => format!("{fmt} (was {orig})"),
                _ => String::new(),
            };
            if let Some(row) = self.project_rows.iter_mut().find(|r| r.hash == hash as i32) {
                row.name = file_stem_of(&entry.path).into();
                row.ext = ext_of(&entry.path).into();
                row.size = human_size(size).into();
                row.dims = dims.into();
                row.fmt = fmt.into();
                row.warn = warn.into();
                row.missing = missing;
                row.image = self.project_imgs.get(&hash).cloned().unwrap_or_default();
            }
            if !self.project_imgs.contains_key(&hash) && !missing {
                self.project_thumb_total += 1;
                let gen = self.project_gen;
                let tx = self.thumb_tx.clone();
                let path = abs.clone();
                std::thread::spawn(move || {
                    if let Ok(thumb) = texmod_core::convert::load_thumbnail(&path, 96) {
                        let _ = tx.send(ProjThumb {
                            gen,
                            hash,
                            width: thumb.width,
                            height: thumb.height,
                            rgba: thumb.rgba,
                        });
                    }
                });
            }
            self.push_project_rows();
        }
    }

    fn read_formats(dir: &Path) -> HashMap<u32, String> {
        let mut out = HashMap::new();
        if let Ok(text) = std::fs::read_to_string(dir.join("texmod.formats")) {
            for line in text.lines() {
                if let Some((h, f)) = line.split_once('=') {
                    if let Ok(hash) = u32::from_str_radix(h.trim().trim_start_matches("0x"), 16) {
                        out.insert(hash, f.trim().to_string());
                    }
                }
            }
        }
        out
    }

    fn rgba_image(rgba: &[u8], w: u32, h: u32) -> Option<slint::Image> {
        if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return None;
        }
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba, w, h);
        Some(slint::Image::from_rgba8(buf))
    }

    /// Ask DWM for dark window frames, so the native title bars match the app.
    #[cfg(windows)]
    fn dark_title_bars() {
        use std::ffi::c_void;

        #[link(name = "user32")]
        extern "system" {
            fn FindWindowW(class: *const u16, title: *const u16) -> *mut c_void;
            fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        }
        #[link(name = "dwmapi")]
        extern "system" {
            fn DwmSetWindowAttribute(
                hwnd: *mut c_void,
                attribute: u32,
                value: *const c_void,
                size: u32,
            ) -> i32;
        }

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        let pid = std::process::id();
        for title in ["TexMod2", "Steam library", "Texture explorer"] {
            let hwnd = unsafe { FindWindowW(std::ptr::null(), wide(title).as_ptr()) };
            if hwnd.is_null() {
                continue;
            }
            let mut owner = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, &mut owner) };
            if owner != pid {
                continue;
            }
            let on: i32 = 1;
            // DWMWA_USE_IMMERSIVE_DARK_MODE: 20 on Windows 10 2004+, 19 before.
            for attribute in [20u32, 19] {
                let rc = unsafe {
                    DwmSetWindowAttribute(hwnd, attribute, &on as *const i32 as *const c_void, 4)
                };
                if rc == 0 {
                    break;
                }
            }
        }
    }

    #[cfg(not(windows))]
    fn dark_title_bars() {}

    fn delivery_index(s: &str) -> i32 {
        match texmod_host::Delivery::parse(s) {
            texmod_host::Delivery::Auto => 0,
            texmod_host::Delivery::Inject => 1,
            texmod_host::Delivery::Asi => 2,
            texmod_host::Delivery::DropIn => 3,
        }
    }

    fn delivery_str(i: i32) -> &'static str {
        match i {
            1 => "inject",
            2 => "asi",
            3 => "dropin",
            _ => "auto",
        }
    }

    const FORMATS: [&str; 5] = ["dds", "png", "tga", "bmp", "jpg"];
    /// Minimum-dimension filter choices (`0` = any).
    const TEX_MIN_SIZES: [u32; 6] = [0, 64, 128, 256, 512, 1024];
    const TEX_MIN_LABELS: [&str; 6] = ["Any size", "64+", "128+", "256+", "512+", "1024+"];
    /// D3D format names offered in the Textures-tab filter.
    const TEX_FORMATS: [&str; 9] = [
        "Any", "DXT1", "DXT3", "DXT5", "ATI1", "ATI2", "A8R8G8B8", "X8R8G8B8", "R5G6B5",
    ];
    const TEX_SORTS: [&str; 5] = ["Hash", "Size ↓", "Newest", "Format", "Dimensions"];

    fn format_index(s: &str) -> i32 {
        FORMATS
            .iter()
            .position(|f| f.eq_ignore_ascii_case(s))
            .unwrap_or(0) as i32
    }

    fn tex_min_index(v: u32) -> i32 {
        TEX_MIN_SIZES.iter().position(|&x| x == v).unwrap_or(0) as i32
    }

    fn tex_format_index(s: &str) -> i32 {
        if s.trim().is_empty() {
            return 0;
        }
        TEX_FORMATS
            .iter()
            .position(|f| f.eq_ignore_ascii_case(s.trim()))
            .unwrap_or(0) as i32
    }

    impl State {
        fn new(ui: slint::Weak<AppWindow>) -> Self {
            let mut cfg = load_config();
            cfg.game_exe = normalize_exe(&cfg.game_exe);
            for entry in &mut cfg.library {
                entry.exe = normalize_exe(&entry.exe);
            }
            let game_key = game_key_of(&cfg.game_exe);
            if cfg.games.is_empty() && !cfg.packages.is_empty() {
                cfg.games.insert(
                    game_key.clone(),
                    GameCfg {
                        packages: std::mem::take(&mut cfg.packages),
                        ..Default::default()
                    },
                );
            }
            if !cfg.launch_options_per_game {
                let g = cfg.games.entry(game_key.clone()).or_default();
                g.launch_args = cfg.launch_args.clone();
                g.dx9_args = cfg.dx9_args;
                g.launch_via_steam = cfg.launch_via_steam;
                cfg.launch_options_per_game = true;
            }
            if let Some(g) = cfg.games.get(&game_key) {
                cfg.launch_args = g.launch_args.clone();
                cfg.dx9_args = g.dx9_args;
                cfg.launch_via_steam = g.launch_via_steam;
            }
            if !cfg.delivery_per_game {
                let g = cfg.games.entry(game_key.clone()).or_default();
                g.delivery = cfg.delivery.clone();
                g.asi_override = cfg.asi_override;
                cfg.delivery_per_game = true;
            }
            if let Some(g) = cfg.games.get(&game_key) {
                cfg.delivery = g.delivery.clone();
                cfg.asi_override = g.asi_override;
            }
            // Older configs only knew one game: seed the library with it so the
            // sidebar is useful right away.
            if cfg.library.is_empty() && !cfg.game_exe.is_empty() {
                let exe = cfg.game_exe.clone();
                let ident = texmod_host::gameinfo::identify(Path::new(&exe));
                cfg.library.push(LibraryEntry {
                    exe,
                    name: ident.name,
                    app_id: ident.app_id,
                    source: if ident.app_id.is_some() {
                        "steam".into()
                    } else {
                        "local".into()
                    },
                    last_played: 0,
                });
            }
            let library = std::mem::take(&mut cfg.library);
            let (load_tx, load_rx) = channel();
            let (thumb_tx, thumb_rx) = channel();
            let (project_load_tx, project_load_rx) = channel();
            let (chaos_tx, chaos_rx) = channel();
            let (bg_tx, bg_rx) = channel();
            let (run_tx, run_rx) = channel();
            let (steam_tx, steam_rx) = channel();
            let (steam_exe_tx, steam_exe_rx) = channel();
            let build_out_v = String::new();
            let build_dir_v = String::new();
            let build_comment_v = String::new();
            let mut st = State {
                ui,
                cfg,
                server: None,
                packages: Vec::new(),
                games: std::mem::take(&mut BTreeMap::new()),
                game_key,
                status: "Ready.".into(),
                running: HashMap::new(),
                temporary_install: std::collections::HashSet::new(),
                installed: false,
                run_tx,
                run_rx,
                library,
                library_view: Vec::new(),
                selected_game: None,
                game_search: String::new(),
                game_icons: HashMap::new(),
                image_cache: HashMap::new(),
                steam_window: None,
                steam: SteamBrowser::default(),
                steam_tx,
                steam_rx,
                steam_exe_tx,
                steam_exe_rx,
                tex_items: Vec::new(),
                tex_view: Vec::new(),
                search_v: String::new(),
                thumbs: HashMap::new(),
                requested: HashSet::new(),
                selected_tex: None,
                project: None,
                project_imgs: HashMap::new(),
                project_rows: Vec::new(),
                project_view_hashes: Vec::new(),
                explorer_sel_hash: None,
                orig_thumbs: HashMap::new(),
                project_loading: false,
                project_progress: String::new(),
                project_gen: 0,
                project_load_gen: 0,
                build_loading: false,
                build_progress: String::new(),
                project_thumb_total: 0,
                project_thumb_done: 0,
                project_last_push: None,
                project_dups: 0,
                project_missing: 0,
                project_dup_files: 0,
                explorer: None,
                explorer_view_v: 0,
                explorer_search: String::new(),
                chaos_window: None,
                manifest_window: None,
                chaos_source_v: String::new(),
                chaos_output_v: String::new(),
                chaos_percent: 100,
                chaos_source_percent: 100,
                chaos_aspect: true,
                chaos_unsafe: false,
                chaos_add: true,
                chaos_running: false,
                chaos_status: String::new(),
                chaos_tx,
                chaos_rx,
                build_dir_v,
                manifest_v: None,
                use_manifest_v: true,
                pending_build_dir: None,
                build_out_v,
                build_comment_v,
                update_base_v: String::new(),
                update_dir_v: String::new(),
                load_tx,
                load_rx,
                thumb_tx,
                thumb_rx,
                project_load_tx,
                project_load_rx,
                bg_tx,
                bg_rx,
                pending_loads: 0,
                packages_loaded: true,
                greeting_dirty: true,
                dirty_cfg: false,
                inited: false,
                last_alive_check: std::time::Instant::now(),
                key_capture: None,
            };
            // games were moved into cfg; recover them
            st.games = std::mem::take(&mut st.cfg.games);
            // Restore the last selected game (or the first one in the library).
            if !st.cfg.game_exe.is_empty() {
                st.selected_game = st
                    .library
                    .iter()
                    .position(|e| exe_key(&e.exe) == exe_key(&st.cfg.game_exe));
                st.game_key = game_key_of(&st.cfg.game_exe);
                st.cfg.out_dir = st
                    .games
                    .get(&st.game_key)
                    .map(|g| g.out_dir.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| default_out_dir_for_exe(&st.cfg.game_exe));
            }
            if st.selected_game.is_none() {
                if let Some(first) = st.library.first() {
                    st.cfg.game_exe = first.exe.clone();
                    st.game_key = game_key_of(&st.cfg.game_exe);
                    st.selected_game = Some(0);
                    st.cfg.out_dir = st
                        .games
                        .get(&st.game_key)
                        .map(|g| g.out_dir.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| default_out_dir_for_exe(&st.cfg.game_exe));
                }
            }
            st.installed = st
                .games
                .get(&st.game_key)
                .map(|g| g.installed)
                .unwrap_or(false);
            st.push_game_state();
            st.push_logging_state();
            st.push_build_state();
            st.push_textures();
            st.push_library();
            let status = st.status.clone();
            st.set_status(status);
            st
        }

        fn push_logging_state(&self) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_out_dir(self.cfg.out_dir.clone().into());
                ui.set_extract_format(format_index(&self.cfg.format));
                ui.set_save_all(self.cfg.save_all);
                ui.set_cache_all(self.cfg.cache_all);
                ui.set_filter_drawn(self.cfg.filter_drawn);
                ui.set_overlay_enabled(self.cfg.replace_overlay);
                ui.set_overlay_opacity(self.cfg.opacity as f32);
                ui.set_highlight(self.cfg.highlight);
                ui.set_key_save(vk_name(self.cfg.log_key).into());
                ui.set_key_overlay(vk_name(self.cfg.overlay_key).into());
                ui.set_key_prev(vk_name(self.cfg.prev_key).into());
                ui.set_key_next(vk_name(self.cfg.next_key).into());
                ui.set_key_reload(vk_name(self.cfg.reload_key).into());
            }
        }

        fn texture_source(&self, hash: u32) -> Option<(String, String)> {
            for p in self.packages.iter().filter(|p| p.enabled) {
                if let Some(d) = p.defs.iter().find(|d| d.hash == hash) {
                    return Some((p.name.clone(), d.path.clone()));
                }
            }
            None
        }

        fn push_textures(&mut self) {
            let mut view: Vec<(u32, u32, u32, u32, u64)> = self.tex_items.clone();
            view.sort_by_key(|t| t.0);
            self.tex_view = view;
            let mut rows: Vec<TexRow> = Vec::new();
            for (hash, w, h, fmt, _time) in &self.tex_view {
                let img = self.thumbs.get(hash).cloned().unwrap_or_default();
                let mut text = format!("0x{hash:08X}  {w}x{h}  {}", fmt_name(*fmt));
                if let Some((_pkg, path)) = self.texture_source(*hash) {
                    let stem = file_stem_of(&path);
                    if !stem.is_empty() {
                        text.push_str(&format!("  {stem}"));
                    }
                }
                rows.push(TexRow {
                    hash: *hash as i32,
                    text: text.into(),
                    image: img,
                });
            }
            let total = self.tex_items.len();
            let shown = self.tex_view.len();
            let selected = self
                .selected_tex
                .and_then(|h| self.tex_view.iter().position(|t| t.0 == h))
                .map(|i| i as i32)
                .unwrap_or(-1);
            if let Some(ui) = self.ui.upgrade() {
                ui.set_textures(ModelRc::new(VecModel::from(rows)));
                ui.set_tex_count(
                    if shown == total {
                        format!("{shown} textures")
                    } else {
                        format!("{shown} of {total} textures")
                    }
                    .into(),
                );
                ui.set_tex_min_size(tex_min_index(self.cfg.tex_min_size));
                ui.set_tex_format(tex_format_index(&self.cfg.tex_format));
                ui.set_tex_sort(self.cfg.tex_sort);
                ui.set_selected_tex(selected);
            }
        }

        fn request_thumbs(&mut self) {
            if self.server.is_none() {
                return;
            }
            let want: Vec<u32> = self
                .tex_view
                .iter()
                .map(|t| t.0)
                .filter(|h| !self.thumbs.contains_key(h) && !self.requested.contains(h))
                .take(256)
                .collect();
            for h in want {
                self.requested.insert(h);
                if let Some(s) = &self.server {
                    s.broadcast(ServerMessage::RequestThumbnail { hash: h });
                }
            }
        }

        fn tick(&mut self) {
            if !self.inited {
                self.inited = true;
                self.start_server();
                self.packages_loaded = true;
                if let Some(g) = self.games.get(&self.game_key).cloned() {
                    self.queue_saved_packages(g.packages);
                }
            }

            // Safety net for launchers (especially Steam): if the watcher missed
            // a very short-lived process, do not leave the UI stuck in "Running"
            // forever.
            if self.last_alive_check.elapsed() >= Duration::from_secs(2) {
                self.last_alive_check = std::time::Instant::now();
                let dead: Vec<(String, String)> = self
                    .running
                    .iter()
                    .filter(|(key, run)| {
                        if run.started.elapsed() < Duration::from_secs(40) {
                            return false;
                        }
                        let dir = self
                            .library
                            .iter()
                            .find(|e| game_key_of(&e.exe) == **key)
                            .and_then(|e| Path::new(&e.exe).parent());
                        dir.map_or(true, |d| {
                            texmod_host::process::find_images_in_dir(d).is_empty()
                        })
                    })
                    .map(|(key, run)| (key.clone(), run.label.clone()))
                    .collect();
                for (key, label) in dead {
                    self.clear_running(&key);
                    run_pending_cleanups(&key);
                    self.set_status(format!("{label} is no longer running."));
                }
            }

            while let Ok(msg) = self.load_rx.try_recv() {
                self.pending_loads = self.pending_loads.saturating_sub(1);
                match msg {
                    LoadMsg::Ok(key, p) => {
                        if key == self.game_key {
                            let p = *p;
                            if let Some(slot) = self.packages.iter_mut().find(|q| q.path == p.path)
                            {
                                slot.name = p.name;
                                slot.defs = p.defs;
                                slot.entry_count = p.entry_count;
                                slot.total_bytes = p.total_bytes;
                                slot.duplicates = p.duplicates;
                                slot.comment = p.comment;
                                slot.kind = p.kind;
                                slot.state = PackageState::Loaded;
                            }
                            self.greeting_dirty = true;
                            self.push_game_state();
                        }
                    }
                    LoadMsg::Err(key, path, e) => {
                        if key == self.game_key {
                            self.fail_placeholder(&path, e.clone());
                            self.log_line(&format!("package {}: {e}", path.display()));
                            self.set_status(format!("Load failed: {e}"));
                            self.dirty_cfg = true;
                            self.push_game_state();
                        }
                    }
                }
            }
            while let Ok(msg) = self.project_load_rx.try_recv() {
                match msg {
                    ProjectMsg::Loaded(loaded) if loaded.gen == self.project_load_gen => {
                        self.adopt_project(*loaded);
                    }
                    ProjectMsg::Err(gen, e) if gen == self.project_load_gen => {
                        self.build_loading = false;
                        self.build_progress = String::new();
                        self.project = None;
                        self.project_rows.clear();
                        self.push_build_state();
                        self.push_project_rows();
                        self.set_status(format!("Open folder failed: {e}"));
                    }
                    _ => {}
                }
            }
            let mut got_thumb = false;
            let mut processed = 0usize;
            let started = std::time::Instant::now();
            while let Ok(t) = self.thumb_rx.try_recv() {
                if t.gen != self.project_gen {
                    continue;
                }
                if let Some(img) = rgba_image(&t.rgba, t.width, t.height) {
                    self.project_imgs.insert(t.hash, img.clone());
                    if let Some(row) = self
                        .project_rows
                        .iter_mut()
                        .find(|r| r.hash == t.hash as i32)
                    {
                        row.image = img;
                    }
                }
                self.project_thumb_done += 1;
                got_thumb = true;
                processed += 1;
                // Building a 64px Slint image is cheap, but doing hundreds in
                // one tick is not: keep the UI responsive while previews stream.
                if processed >= 12 || started.elapsed() >= Duration::from_millis(8) {
                    break;
                }
            }
            if got_thumb {
                self.project_loading = self.project_thumb_done < self.project_thumb_total;
                self.project_progress = if self.project_loading {
                    format!(
                        "Loading previews… {}/{}",
                        self.project_thumb_done, self.project_thumb_total
                    )
                } else {
                    String::new()
                };
                let throttle = self
                    .project_last_push
                    .map_or(true, |t| t.elapsed().as_millis() >= 300);
                if throttle || !self.project_loading {
                    self.project_last_push = Some(std::time::Instant::now());
                    self.push_project_rows();
                }
            }
            if self.pending_loads == 0 && !self.packages_loaded {
                self.packages_loaded = true;
                self.dirty_cfg = true;
            }
            while let Ok(s) = self.bg_rx.try_recv() {
                self.set_status(s);
            }
            while let Ok(msg) = self.chaos_rx.try_recv() {
                match msg {
                    ChaosMsg::Done(path, n, target) => self.chaos_done(path, n, target),
                    ChaosMsg::Err(e) => {
                        self.chaos_running = false;
                        self.chaos_status = format!("Chaos Mix failed: {e}");
                        self.push_chaos();
                    }
                }
            }
            while let Ok(key) = self.run_rx.try_recv() {
                self.clear_running(&key);
            }
            while let Ok(msg) = self.steam_rx.try_recv() {
                self.steam.loading = false;
                match msg {
                    SteamMsg::Scanned(entries) => {
                        self.steam.entries = Some(entries);
                        self.steam.selected = None;
                        self.steam.exes.clear();
                        self.steam.exes_loading = false;
                        self.steam.exe_app = None;
                    }
                }
                self.push_steam();
            }
            while let Ok(SteamExeMsg::Done(app_id, exes)) = self.steam_exe_rx.try_recv() {
                if self.steam.exe_app == Some(app_id) {
                    self.steam.exes = exes;
                    self.steam.exe_index = 0;
                    self.steam.exes_loading = false;
                    self.push_steam();
                }
            }

            let thumbs = self
                .server
                .as_ref()
                .map(|s| s.take_thumbnails())
                .unwrap_or_default();
            if !thumbs.is_empty() {
                let mut selected_img = None;
                for (hash, w, h, rgba) in thumbs {
                    if let Some(img) = rgba_image(&rgba, w, h) {
                        self.thumbs.insert(hash, img.clone());
                        if self.selected_tex == Some(hash) {
                            selected_img = Some(img);
                        }
                    }
                }
                self.push_textures();
                if let (Some(img), Some(ui)) = (selected_img, self.ui.upgrade()) {
                    ui.set_preview(img);
                }
            }
            let originals = self
                .server
                .as_ref()
                .map(|s| s.take_original_thumbnails())
                .unwrap_or_default();
            for (hash, w, h, rgba) in originals {
                if let Some(img) = rgba_image(&rgba, w, h) {
                    self.orig_thumbs.insert(hash, img.clone());
                    if self.explorer_sel_hash == Some(hash) {
                        self.push_explorer_comparison();
                    }
                }
            }
            let items: Vec<(u32, u32, u32, u32, u64)> = match &self.server {
                Some(server) => {
                    let mut items = Vec::new();
                    let games = server.games();
                    let want = Path::new(&self.cfg.game_exe)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_ascii_lowercase());
                    // Like the in-game overlay, show only the selected game's
                    // textures. If its exe name cannot be matched (e.g. a
                    // launcher handed the process on), use the most recently
                    // connected process rather than merging every session.
                    let matching: Vec<&texmod_host::GameInfo> = games
                        .iter()
                        .filter(|g| {
                            Path::new(&g.exe)
                                .file_name()
                                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                                .is_some_and(|name| want.as_ref() == Some(&name))
                        })
                        .collect();
                    let chosen: Vec<&texmod_host::GameInfo> = if matching.is_empty() {
                        games.last().into_iter().collect()
                    } else {
                        matching.last().copied().into_iter().collect()
                    };
                    for g in chosen {
                        items.extend(server.textures(g.id));
                    }
                    // If the selected game has no textures (wrong launcher/exe,
                    // or a connection that only just attached), fall back to the
                    // union so the desktop list is never silently empty while an
                    // overlay shows a live game.
                    if items.is_empty() {
                        for g in &games {
                            items.extend(server.textures(g.id));
                        }
                    }
                    items.sort_by_key(|t| t.0);
                    items.dedup_by_key(|t| t.0);
                    items
                }
                None => Vec::new(),
            };
            if items != self.tex_items {
                self.tex_items = items;
                self.push_textures();
                if self.chaos_window.is_some() {
                    self.push_chaos();
                }
            }
            if let Some(hash) = self.selected_tex {
                if !self.tex_items.iter().any(|t| t.0 == hash) {
                    self.selected_tex = None;
                    self.thumbs.clear();
                    self.requested.clear();
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_selected_tex(-1);
                        ui.set_preview(slint::Image::default());
                        ui.set_preview_info("".into());
                    }
                }
            }
            let settings = self.server.as_ref().and_then(|s| s.take_settings());
            if let Some(set) = settings {
                #[allow(unused_mut)]
                let mut out_dir = set.out_dir.clone();
                #[cfg(not(windows))]
                {
                    let drive_c = texmod_host::steam::detect(Path::new(&self.cfg.game_exe))
                        .and_then(|a| a.prefix())
                        .map(|p| p.join("drive_c"));
                    if let Some(p) =
                        texmod_host::winepath::wine_to_linux_with(&set.out_dir, drive_c.as_deref())
                    {
                        out_dir = p.display().to_string();
                    }
                }
                let changed = self.cfg.format != set.format
                    || self.cfg.out_dir != out_dir
                    || self.cfg.filter_drawn != set.filter_drawn
                    || self.cfg.opacity != set.opacity
                    || self.cfg.save_all != set.save_all
                    || self.cfg.test_pattern != set.test_pattern
                    || self.cfg.highlight != set.highlight
                    || set.rev > self.cfg.settings_rev;
                self.cfg.format = set.format;
                self.cfg.out_dir = out_dir;
                self.cfg.filter_drawn = set.filter_drawn;
                self.cfg.settings_rev = self.cfg.settings_rev.max(set.rev);
                self.cfg.opacity = set.opacity;
                self.cfg.save_all = set.save_all;
                self.cfg.test_pattern = set.test_pattern;
                self.cfg.highlight = set.highlight;
                self.dirty_cfg = true;
                self.push_logging_state();
                if changed {
                    self.greeting_dirty = true;
                }
            }

            if self.greeting_dirty {
                self.greeting_dirty = false;
                self.refresh_greeting();
            }
            if self.dirty_cfg {
                self.dirty_cfg = false;
                save_config(&self.config());
            }
            self.request_thumbs();
        }

        fn on_key_captured(&mut self, text: &str) {
            let Some(target) = self.key_capture.take() else {
                return;
            };
            if let Some(ui) = self.ui.upgrade() {
                ui.set_capturing(false);
            }
            if let Some(vk) = char_to_vk(text) {
                match target {
                    0 => self.cfg.log_key = vk,
                    1 => self.cfg.overlay_key = vk,
                    2 => self.cfg.prev_key = vk,
                    3 => self.cfg.next_key = vk,
                    _ => self.cfg.reload_key = vk,
                }
                self.dirty_cfg = true;
                self.greeting_dirty = true;
                self.push_logging_state();
            }
        }
    }

    fn fmt_name(fmt: u32) -> String {
        match fmt {
            0x3154_5844 => "DXT1".into(),
            0x3254_5844 => "DXT2".into(),
            0x3354_5844 => "DXT3".into(),
            0x3454_5844 => "DXT4".into(),
            0x3554_5844 => "DXT5".into(),
            0x3149_5441 => "ATI1".into(),
            0x3249_5441 => "ATI2".into(),
            21 => "A8R8G8B8".into(),
            22 => "X8R8G8B8".into(),
            23 => "R5G6B5".into(),
            0 => "UNKNOWN".into(),
            other => format!("0x{other:X}"),
        }
    }

    fn install_callbacks(ui: &AppWindow, state: &Rc<RefCell<State>>) {
        fn run<F: FnOnce(&mut State)>(state: &Rc<RefCell<State>>, f: F) {
            let mut s = state.borrow_mut();
            f(&mut s);
        }
        macro_rules! c0 {
            ($setter:ident, $f:expr) => {{
                let st = state.clone();
                let f = $f;
                ui.$setter(move || run(&st, &f));
            }};
        }
        macro_rules! c1 {
            ($setter:ident, $f:expr) => {{
                let st = state.clone();
                let f = $f;
                ui.$setter(move |a| run(&st, |s| f(s, a)));
            }};
        }
        macro_rules! c2 {
            ($setter:ident, $f:expr) => {{
                let st = state.clone();
                let f = $f;
                ui.$setter(move |a, b| run(&st, |s| f(s, a, b)));
            }};
        }

        // Game
        c0!(on_choose_game, |s: &mut State| s.change_executable());
        c1!(on_select_game, |s: &mut State, i: i32| {
            if let Some(&idx) = s.library_view.get(i as usize) {
                s.select_library(idx);
            }
        });
        c0!(on_add_game, |s: &mut State| s.add_game_dialog());
        c0!(on_remove_game, |s: &mut State| s.remove_selected_game());
        c0!(on_open_steam, |s: &mut State| s.open_steam());
        c1!(on_filter_games, |s: &mut State, v: slint::SharedString| {
            s.game_search = v.to_string();
            s.push_library();
        });
        c0!(on_open_game_folder, |s: &mut State| {
            if let Some(dir) = s.game_dir() {
                open_folder(&dir);
            }
        });
        c1!(on_set_delivery, |s: &mut State, i: i32| {
            s.cfg.delivery = delivery_str(i).to_string();
            s.dirty_cfg = true;
            s.push_game_state();
        });
        c0!(on_launch_opts_changed, |s: &mut State| {
            s.sync_launch_opts();
            s.dirty_cfg = true;
        });
        c0!(on_pick_launcher, |s: &mut State| {
            if let Some(f) = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
            {
                s.cfg.launcher_exe = f.display().to_string();
                s.dirty_cfg = true;
                s.push_game_state();
            }
        });
        c0!(on_play, |s: &mut State| s.play());
        c0!(on_force_stop, |s: &mut State| s.force_stop_game());
        c0!(on_toggle_install, |s: &mut State| s.toggle_install());
        c0!(on_add_package, |s: &mut State| s.add_package_dialog());
        c0!(on_reload_packages, |s: &mut State| s.reload_packages_now());
        c0!(on_extract_enabled, |s: &mut State| s
            .extract_enabled_packages());
        c0!(on_merge_enabled, |s: &mut State| s.merge_enabled_packages());
        c2!(on_move_package, |s: &mut State, i: i32, d: i32| {
            let i = i as usize;
            let j = (i as i32 + d).clamp(0, s.packages.len() as i32 - 1) as usize;
            if i < s.packages.len() && i != j {
                s.packages.swap(i, j);
                s.dirty_cfg = true;
                s.greeting_dirty = true;
                s.push_game_state();
            }
        });
        c1!(on_remove_package, |s: &mut State, i: i32| {
            let i = i as usize;
            if i < s.packages.len() {
                s.packages.remove(i);
                s.dirty_cfg = true;
                s.greeting_dirty = true;
                s.push_game_state();
            }
        });
        c2!(on_toggle_package, |s: &mut State, i: i32, v: bool| {
            let i = i as usize;
            if let Some(p) = s.packages.get_mut(i) {
                if matches!(p.state, PackageState::Loading | PackageState::Failed(_)) {
                    return;
                }
                p.enabled = v;
                s.dirty_cfg = true;
                s.greeting_dirty = true;
                s.push_game_state();
            }
        });

        // Logging
        c0!(on_pick_out_dir, |s: &mut State| {
            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                s.cfg.out_dir = d.display().to_string();
                s.dirty_cfg = true;
                s.greeting_dirty = true;
                s.push_logging_state();
            }
        });
        c1!(on_set_format, |s: &mut State, v: slint::SharedString| {
            s.cfg.format = v.to_string();
            s.dirty_cfg = true;
            s.greeting_dirty = true;
        });
        c0!(on_logging_changed, |s: &mut State| {
            if let Some(ui) = s.ui.upgrade() {
                let new_filter = ui.get_filter_drawn();
                if new_filter != s.cfg.filter_drawn {
                    s.cfg.settings_rev = s.cfg.settings_rev.saturating_add(1);
                }
                s.cfg.save_all = ui.get_save_all();
                s.cfg.cache_all = ui.get_cache_all();
                s.cfg.filter_drawn = new_filter;
                s.cfg.replace_overlay = ui.get_overlay_enabled();
                s.cfg.opacity = ui.get_overlay_opacity() as u32;
                s.cfg.highlight = ui.get_highlight();
            }
            s.dirty_cfg = true;
            s.greeting_dirty = true;
        });
        c1!(on_rebind_key, |s: &mut State, i: i32| {
            s.key_capture = Some(i as usize);
            if let Some(ui) = s.ui.upgrade() {
                ui.set_capturing(true);
            }
        });
        c1!(on_clear_key, |s: &mut State, i: i32| {
            match i {
                0 => s.cfg.log_key = 0,
                1 => s.cfg.overlay_key = 0,
                2 => s.cfg.prev_key = 0,
                3 => s.cfg.next_key = 0,
                _ => s.cfg.reload_key = 0,
            }
            s.dirty_cfg = true;
            s.greeting_dirty = true;
            s.push_logging_state();
        });

        // Build
        c0!(on_pick_build_folder, |s: &mut State| {
            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                if let Some(ui) = s.ui.upgrade() {
                    ui.set_build_mode(0);
                }
                s.build_dir_v = d.display().to_string();
                s.build_out_v = d.with_extension("tpf").display().to_string();
                s.ask_about_manifest(d);
            }
        });
        c0!(on_reload_build, |s: &mut State| {
            s.manifest_v = project::Project::detected_manifest(Path::new(&s.build_dir_v));
            s.load_project();
        });
        c1!(on_set_use_manifest, |s: &mut State, v: bool| {
            s.use_manifest_v = v;
            s.load_project();
        });
        c0!(on_build_options_changed, |s: &mut State| {
            if let Some(ui) = s.ui.upgrade() {
                s.cfg.build_compress = ui.get_build_compress();
                s.cfg.build_mipmaps = ui.get_build_mipmaps();
            }
            s.dirty_cfg = true;
            s.push_build_state();
        });
        c0!(on_import_package, |s: &mut State| s
            .import_package_into_build());
        c0!(on_convert_folder, |s: &mut State| s.convert_build_folder());
        c0!(on_split_alpha_folder, |s: &mut State| s
            .split_alpha_build_folder());
        c0!(on_open_chaos, |s: &mut State| s.open_chaos());
        c0!(on_build_package, |s: &mut State| {
            let Some(p) = &s.project else {
                s.set_status("Choose a textures folder first.");
                return;
            };
            let comment = (!s.build_comment_v.is_empty()).then_some(s.build_comment_v.as_str());
            let options = s.build_options();
            let out = s.build_out_v.clone();
            match p
                .build_with(comment, options)
                .map_err(|e| e.to_string())
                .and_then(|bytes| output_package_bytes(bytes, &out))
            {
                Ok(bytes) => match std::fs::write(&out, bytes) {
                    Ok(()) => s.offer_built_package(&out),
                    Err(e) => s.set_status(format!("Write failed: {e}")),
                },
                Err(e) => s.set_status(format!("Build failed: {e}")),
            }
        });
        c0!(on_pick_update_base, |s: &mut State| {
            if let Some(f) = rfd::FileDialog::new()
                .add_filter("TexMod package", &["tpf"])
                .pick_file()
            {
                if s.build_out_v.is_empty() {
                    s.build_out_v = f
                        .with_file_name(format!(
                            "{}_updated.tpf",
                            f.file_stem().and_then(|n| n.to_str()).unwrap_or("package")
                        ))
                        .display()
                        .to_string();
                }
                s.set_update_base(f.display().to_string());
            }
        });
        c0!(on_pick_update_folder, |s: &mut State| {
            if let Some(d) = rfd::FileDialog::new().pick_folder() {
                s.set_update_dir(d.display().to_string());
            }
        });
        c0!(on_update_package, |s: &mut State| s.build_update());

        // Explorer (separate window; wired in install_explorer_callbacks)
        c0!(on_open_explorer, |s: &mut State| {
            s.push_project_rows();
            if let Some(e) = &s.explorer {
                let _ = e.show();
            }
            dark_title_bars();
        });

        // Textures
        c1!(on_select_tex, |s: &mut State, i: i32| s.select_texture(i));
        c1!(
            on_search_changed,
            |s: &mut State, v: slint::SharedString| {
                s.search_v = v.to_string();
                s.push_textures();
            }
        );
        c1!(
            on_set_tex_min_size,
            |s: &mut State, label: slint::SharedString| {
                let label = label.to_string();
                let idx = TEX_MIN_LABELS.iter().position(|l| *l == label).unwrap_or(0);
                s.cfg.tex_min_size = TEX_MIN_SIZES[idx];
                s.dirty_cfg = true;
                s.push_textures();
            }
        );
        c1!(
            on_set_tex_format,
            |s: &mut State, label: slint::SharedString| {
                let label = label.to_string();
                s.cfg.tex_format = if label.eq_ignore_ascii_case("Any") {
                    String::new()
                } else {
                    label
                };
                s.dirty_cfg = true;
                s.push_textures();
            }
        );
        c1!(
            on_set_tex_sort,
            |s: &mut State, label: slint::SharedString| {
                let label = label.to_string();
                s.cfg.tex_sort = TEX_SORTS.iter().position(|l| *l == label).unwrap_or(0) as i32;
                s.dirty_cfg = true;
                s.push_textures();
            }
        );
        c0!(on_reset_tex_filters, |s: &mut State| {
            s.search_v.clear();
            s.cfg.tex_min_size = 0;
            s.cfg.tex_format.clear();
            s.cfg.tex_sort = 0;
            s.dirty_cfg = true;
            if let Some(ui) = s.ui.upgrade() {
                ui.set_search(String::new().into());
            }
            s.push_textures();
        });
        c0!(on_extract_tex, |s: &mut State| s.extract_selected());
        c0!(on_save_all_tex, |s: &mut State| s.save_all_textures());

        // Key capture
        c1!(
            on_key_captured,
            |s: &mut State, text: slint::SharedString| {
                let t = text.to_string();
                s.on_key_captured(&t);
            }
        );
    }

    impl State {
        fn set_update_base(&mut self, v: String) {
            self.update_base_v = v.clone();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_update_base(v.into());
            }
        }
        fn set_update_dir(&mut self, v: String) {
            self.update_dir_v = v.clone();
            if let Some(ui) = self.ui.upgrade() {
                ui.set_update_dir(v.into());
            }
        }
        fn build_update(&mut self) {
            if self.update_base_v.is_empty()
                || self.update_dir_v.is_empty()
                || self.build_out_v.is_empty()
            {
                self.set_status("Choose a base package, a folder and an output.");
                return;
            }
            let out = self.build_out_v.clone();
            let result = std::fs::read(&self.update_base_v)
                .map_err(|e| format!("Cannot read base: {e}"))
                .and_then(|base| {
                    tpf::update_from_dir(&base, Path::new(&self.update_dir_v), None)
                        .map_err(|e| e.to_string())
                })
                .and_then(|bytes| output_package_bytes(bytes, &out));
            match result {
                Ok(bytes) => match std::fs::write(&out, bytes) {
                    Ok(()) => self.set_status(format!("Updated {out}")),
                    Err(e) => self.set_status(format!("Write failed: {e}")),
                },
                Err(e) => self.set_status(format!("Update failed: {e}")),
            }
        }
        fn rename_project(&mut self, i: usize, name: &str) {
            let Some(p) = &mut self.project else { return };
            let Some(e) = p.entries.get(i) else { return };
            let hash = e.hash;
            if let Err(err) = p.rename(hash, name) {
                self.set_status(format!("Rename failed: {err}"));
            }
            self.project_imgs.remove(&hash);
            self.refresh_project_row(hash);
        }
        fn convert_project(&mut self, i: usize, ext: &str) {
            let options = self.dds_options();
            let Some(p) = &mut self.project else { return };
            let Some(e) = p.entries.get(i) else { return };
            let hash = e.hash;
            match p.convert(hash, ext, options) {
                Ok(c) => self.set_status(format!(
                    "Converted {} to {} ({})",
                    c.source.display(),
                    c.target.display(),
                    c.output_format
                )),
                Err(err) => self.set_status(format!("Convert failed: {err}")),
            }
            self.project_imgs.remove(&hash);
            self.refresh_project_row(hash);
        }

        fn split_project_alpha(&mut self, i: usize) {
            let Some(hash) = self
                .project
                .as_ref()
                .and_then(|p| p.entries.get(i))
                .map(|e| e.hash)
            else {
                return;
            };
            let result = self
                .project
                .as_ref()
                .map(|p| p.split_alpha(hash))
                .unwrap_or_else(|| Ok(None));
            match result {
                Ok(Some(mask)) => self.set_status(format!("Wrote alpha mask {}", mask.display())),
                Ok(None) => self.set_status("That texture has no transparency."),
                Err(err) => self.set_status(format!("Alpha split failed: {err}")),
            }
            self.project_imgs.remove(&hash);
            self.refresh_project_row(hash);
        }

        fn dds_options(&self) -> DdsOptions {
            DdsOptions {
                codec: DdsCodec::Auto,
                mipmaps: self.cfg.build_mipmaps,
            }
        }

        fn build_options(&self) -> tpf::BuildOptions {
            tpf::BuildOptions {
                compress: self.cfg.build_compress,
                codec: DdsCodec::Auto,
                mipmaps: self.cfg.build_mipmaps,
            }
        }

        fn select_texture(&mut self, i: i32) {
            let i = i as usize;
            let Some((hash, w, h, fmt, time)) = self.tex_view.get(i).copied() else {
                return;
            };
            self.selected_tex = Some(hash);
            let source = self.texture_source(hash);
            if let Some(ui) = self.ui.upgrade() {
                ui.set_selected_tex(i as i32);
                match self.thumbs.get(&hash) {
                    Some(img) => ui.set_preview(img.clone()),
                    None => ui.set_preview(slint::Image::default()),
                }
                let mut info = format!("0x{hash:08X}  {w}x{h}  {}", fmt_name(fmt));
                if time > 0 {
                    info.push_str(&format!("  ·  captured {}", fmt_time(time)));
                }
                if let Some((pkg, path)) = &source {
                    info.push_str(&format!("\n{pkg}  ·  {path}"));
                }
                ui.set_preview_info(info.into());
                if ui.get_extract_name().to_string().trim().is_empty() {
                    if let Some((_, path)) = &source {
                        let stem = file_stem_of(path);
                        if !stem.is_empty() {
                            ui.set_extract_name(stem.into());
                        }
                    }
                }
            }
            if !self.thumbs.contains_key(&hash) {
                if let Some(server) = &self.server {
                    server.broadcast(ServerMessage::RequestThumbnail { hash });
                }
            }
            // Keep the in-game selection in sync with the desktop list.
            if let Some(server) = &self.server {
                server.broadcast(ServerMessage::SelectTexture { hash });
            }
            self.greeting_dirty = true;
        }

        /// Save the textures currently shown by the Textures-tab filters. Size and
        /// format filters are evaluated inside the game (uMod-style); a free-text
        /// search narrows the set here and saves those hashes individually.
        fn save_all_textures(&mut self) {
            let Some(server) = &self.server else {
                return;
            };
            if !self.search_v.trim().is_empty() {
                let hashes: Vec<u32> = self.tex_view.iter().map(|t| t.0).collect();
                if hashes.is_empty() {
                    self.set_status("No textures match the filter.");
                    return;
                }
                for hash in &hashes {
                    server.broadcast(ServerMessage::SaveTexture {
                        hash: *hash,
                        format: self.cfg.format.clone(),
                        dir: self.cfg.out_dir.clone(),
                        name: String::new(),
                    });
                }
                self.set_status(format!("Saving {} filtered textures…", hashes.len()));
                return;
            }
            let formats = if self.cfg.tex_format.trim().is_empty() {
                Vec::new()
            } else if self.cfg.tex_format.eq_ignore_ascii_case("DXT3") {
                // DXT2 and DXT3 are the same block layout, so match both.
                vec!["DXT3".to_string(), "DXT2".to_string()]
            } else {
                vec![self.cfg.tex_format.clone()]
            };
            server.broadcast(ServerMessage::SaveAll {
                format: self.cfg.format.clone(),
                dir: self.cfg.out_dir.clone(),
                min_width: self.cfg.tex_min_size,
                min_height: self.cfg.tex_min_size,
                formats,
            });
            self.set_status("Saving all matching textures…");
        }
        fn extract_selected(&mut self) {
            let Some(hash) = self.selected_tex else {
                self.set_status("Select a texture first.");
                return;
            };
            let name = self
                .ui
                .upgrade()
                .map(|ui| ui.get_extract_name().to_string())
                .unwrap_or_default();
            if let Some(server) = &self.server {
                server.broadcast(ServerMessage::SaveTexture {
                    hash,
                    format: self.cfg.format.clone(),
                    dir: self.cfg.out_dir.clone(),
                    name,
                });
                self.set_status("Extracting…");
            }
        }
    }

    pub fn run() -> Result<(), slint::PlatformError> {
        let ui = AppWindow::new()?;
        let state = Rc::new(RefCell::new(State::new(ui.as_weak())));
        install_callbacks(&ui, &state);

        let explorer = ExplorerWindow::new()?;
        install_explorer_callbacks(&explorer, &Rc::downgrade(&state));
        state.borrow_mut().explorer = Some(explorer);

        let steam = SteamWindow::new()?;
        install_steam_callbacks(&steam, &Rc::downgrade(&state));
        state.borrow_mut().steam_window = Some(steam);

        let chaos = ChaosWindow::new()?;
        install_chaos_callbacks(&chaos, &Rc::downgrade(&state));
        state.borrow_mut().chaos_window = Some(chaos);

        let manifest = ManifestWindow::new()?;
        install_manifest_callbacks(&manifest, &Rc::downgrade(&state));
        state.borrow_mut().manifest_window = Some(manifest);

        dark_title_bars();

        let timer = Box::leak(Box::new(slint::Timer::default()));
        {
            let state = state.clone();
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_millis(120),
                move || {
                    let mut s = state.borrow_mut();
                    s.tick();
                },
            );
        }

        // The HWNDs exist only after the event loop has shown the windows.
        let theme_timer = Box::leak(Box::new(slint::Timer::default()));
        theme_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(500),
            dark_title_bars,
        );

        ui.run()
    }

    /// Wire the Steam-library window's callbacks to the shared state.
    fn install_steam_callbacks(steam: &SteamWindow, state: &std::rc::Weak<RefCell<State>>) {
        {
            let st = state.clone();
            steam.on_request_close(move || {
                if let Some(st) = st.upgrade() {
                    if let Some(w) = &st.borrow().steam_window {
                        let _ = w.hide();
                    }
                }
            });
        }
        {
            let st = state.clone();
            steam.on_refresh(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().start_steam_scan();
                }
            });
        }
        {
            let st = state.clone();
            steam.on_search_changed(move |v| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().set_steam_search(v.to_string());
                }
            });
        }
        {
            let st = state.clone();
            steam.on_select(move |i| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().select_steam(i as usize);
                }
            });
        }
        {
            let st = state.clone();
            steam.on_pick_exe(move |i| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().pick_steam_exe(i);
                }
            });
        }
        {
            let st = state.clone();
            steam.on_add_selected(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().add_steam_selected();
                }
            });
        }
    }

    /// Wire the manifest prompt window.
    fn install_manifest_callbacks(
        manifest: &ManifestWindow,
        state: &std::rc::Weak<RefCell<State>>,
    ) {
        {
            let st = state.clone();
            manifest.on_use_manifest(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().resolve_manifest(true);
                }
            });
        }
        {
            let st = state.clone();
            manifest.on_ignore_manifest(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().resolve_manifest(false);
                }
            });
        }
        {
            let st = state.clone();
            manifest.on_request_close(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().cancel_manifest();
                }
            });
        }
    }

    /// Wire the Chaos Mix window's callbacks to the shared state.
    fn install_chaos_callbacks(chaos: &ChaosWindow, state: &std::rc::Weak<RefCell<State>>) {
        {
            let st = state.clone();
            chaos.on_request_close(move || {
                if let Some(st) = st.upgrade() {
                    if let Some(w) = &st.borrow().chaos_window {
                        let _ = w.hide();
                    }
                }
            });
        }
        {
            let st = state.clone();
            chaos.on_browse_source(move || {
                if let Some(d) = rfd::FileDialog::new().pick_folder() {
                    if let Some(st) = st.upgrade() {
                        let mut s = st.borrow_mut();
                        s.chaos_source_v = d.display().to_string();
                        s.push_chaos();
                    }
                }
            });
        }
        {
            let st = state.clone();
            chaos.on_browse_output(move || {
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter("TexMod package", &["tpf"])
                    .set_file_name("chaos.tpf")
                    .save_file()
                {
                    if let Some(st) = st.upgrade() {
                        let mut s = st.borrow_mut();
                        s.chaos_output_v = f.display().to_string();
                        s.push_chaos();
                    }
                }
            });
        }
        {
            let st = state.clone();
            chaos.on_generate(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().generate_chaos();
                }
            });
        }
    }

    /// Wire the separate Texture-explorer window's callbacks to the shared state.
    fn install_explorer_callbacks(
        explorer: &ExplorerWindow,
        state: &std::rc::Weak<RefCell<State>>,
    ) {
        {
            let st = state.clone();
            explorer.on_request_close(move || {
                if let Some(st) = st.upgrade() {
                    if let Some(e) = &st.borrow().explorer {
                        let _ = e.hide();
                    }
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_reload(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().load_project();
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_build(move || {
                if let Some(st) = st.upgrade() {
                    let mut s = st.borrow_mut();
                    let out = s.build_out_v.clone();
                    let options = s.build_options();
                    let result = match &s.project {
                        Some(p) => p
                            .build_with(None, options)
                            .map_err(|e| e.to_string())
                            .and_then(|bytes| output_package_bytes(bytes, &out)),
                        None => Err("No project loaded.".into()),
                    };
                    match result {
                        Ok(bytes) => match std::fs::write(&out, bytes) {
                            Ok(()) => s.offer_built_package(&out),
                            Err(e) => s.set_status(format!("Write failed: {e}")),
                        },
                        Err(e) => s.set_status(format!("Build failed: {e}")),
                    }
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_view_changed(move |v| {
                if let Some(st) = st.upgrade() {
                    let mut s = st.borrow_mut();
                    s.explorer_view_v = v;
                    if let Some(e) = &s.explorer {
                        e.set_view(v);
                    }
                    s.push_project_rows();
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_rename(move |i, name| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().rename_project(i as usize, &name);
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_convert(move |i, ext| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().convert_project(i as usize, &ext);
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_split_alpha(move |i| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().split_project_alpha(i as usize);
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_search_changed(move |v| {
                if let Some(st) = st.upgrade() {
                    let mut s = st.borrow_mut();
                    s.explorer_search = v.to_string();
                    s.push_project_rows();
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_select_row(move |i| {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().select_project_row(i as usize);
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_save_original(move || {
                if let Some(st) = st.upgrade() {
                    st.borrow_mut().save_project_original();
                }
            });
        }
        {
            let st = state.clone();
            explorer.on_open_folder(move || {
                if let Some(st) = st.upgrade() {
                    if let Some(dir) = st.borrow().project.as_ref().map(|p| p.dir.clone()) {
                        open_folder(&dir);
                    }
                }
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn normalizes_windows_paths_for_storage_and_comparison() {
            assert_eq!(
                normalize_exe(r"c:/games/Steam/steamapps/common/Game/game.exe"),
                r"c:\games\Steam\steamapps\common\Game\game.exe"
            );
            assert_eq!(
                exe_key(r"C:/Games/Steam/Game.EXE"),
                exe_key(r"c:\games\steam\game.exe")
            );
            assert_ne!(exe_key(r"C:\a\b.exe"), exe_key(r"D:\a\b.exe"));
        }

        #[test]
        fn decodes_steam_capsule_artwork() {
            let path = std::env::temp_dir().join(format!("texmod2-art-{}.png", std::process::id()));
            let image = image::RgbaImage::from_pixel(4, 2, image::Rgba([10, 20, 30, 255]));
            image.save(&path).expect("write png");
            let loaded = load_image(&path).expect("decode png");
            let size = loaded.size();
            assert_eq!((size.width, size.height), (4, 2));
            let _ = std::fs::remove_file(&path);
        }

        #[test]
        fn splits_quoted_arguments() {
            assert_eq!(
                split_args(r#"-windowed  -res=1920x1080 "C:\a b\c.txt""#),
                ["-windowed", "-res=1920x1080", r"C:\a b\c.txt"]
            );
            assert!(split_args("   ").is_empty());
        }

        #[test]
        fn adds_dx9_switches_once() {
            assert_eq!(
                build_args("", true),
                ["-dx9", "-directx9", "-d3d9"].map(String::from)
            );
            assert_eq!(
                build_args("-dx9 -windowed", true),
                ["-dx9", "-windowed", "-directx9", "-d3d9"].map(String::from)
            );
            assert_eq!(
                build_args("-D3D9", true),
                ["-D3D9", "-dx9", "-directx9"].map(String::from)
            );
            assert_eq!(
                build_args("-windowed", false),
                ["-windowed"].map(String::from)
            );
        }

        #[test]
        fn build_output_can_be_a_zip() {
            let pkg = Package {
                comment: Some("gui".into()),
                entries: vec![texmod_core::package::PackageEntry {
                    hash: 0x1122_3344,
                    name: "a.dds".into(),
                    data: vec![1u8; 16],
                }],
                ..Default::default()
            };
            let tpf = pkg.to_tpf().unwrap();
            let zip = output_package_bytes(tpf, "mod.zip").unwrap();
            let back = Package::from_zip_bytes(&zip).unwrap();
            assert_eq!(back.entries.len(), 1);
            assert_eq!(back.entries[0].hash, 0x1122_3344);
            assert_eq!(back.comment.as_deref(), Some("gui"));
        }

        #[test]
        fn texture_filter_indices_map_both_ways() {
            assert_eq!(tex_min_index(256), 3);
            assert_eq!(tex_format_index("dxt5"), 3);
            assert_eq!(tex_format_index(""), 0);
            assert_eq!(tex_format_index("not-a-format"), 0);
        }
    }
}
