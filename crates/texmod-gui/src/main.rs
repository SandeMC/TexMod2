//! TexMod2 desktop GUI (egui/eframe).
//!
//! Primary flow (mirrors TexMod): add game executables, load/select `.tpf`
//! packages, press **Play**. The proxy is installed and launched, and enabled
//! packages are applied to any game that connects — no manual commit step.
//!
//! Package definitions and the texture bytes needed to apply a package are read
//! on background threads, so the UI never blocks. State persists to
//! `%APPDATA%\TexMod2\config.json`.

#[cfg(not(feature = "gui"))]
fn main() {
    eprintln!(
        "texmod2-gui was built without the `gui` feature.\n\
         Rebuild with: cargo build -p texmod-gui --features gui"
    );
}

#[cfg(feature = "gui")]
fn main() -> eframe::Result<()> {
    app::run()
}

#[cfg(feature = "gui")]
mod app {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{channel, Receiver, Sender};

    use serde::{Deserialize, Serialize};
    use texmod_core::def::{self, DefEntry};
    use texmod_core::protocol::{Replacement, ServerMessage};
    use texmod_core::tpf;

    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Mode {
        Package,
        Logging,
        Build,
    }

    #[derive(Clone)]
    struct LoadedPackage {
        path: PathBuf,
        name: String,
        enabled: bool,
        defs: Vec<DefEntry>,
    }

    #[derive(Default, Serialize, Deserialize)]
    struct PackageCfg {
        path: String,
        enabled: bool,
    }

    #[derive(Default, Serialize, Deserialize)]
    struct Config {
        packages: Vec<PackageCfg>,
        game_exe: String,
        proxy_path: String,
        out_dir: String,
        format: String,
        save_all: bool,
        filter_drawn: bool,
        translucent: bool,
        replace_overlay: bool,
        log_key: u32,
        test_pattern: bool,
    }

    fn config_path() -> PathBuf {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join("TexMod2").join("config.json")
    }

    fn load_config() -> Config {
        std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save_config(cfg: &Config) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(s) = serde_json::to_string_pretty(cfg) {
            let _ = std::fs::write(path, s);
        }
    }

    /// Append a line to `%APPDATA%\TexMod2\gui.log` for diagnostics.
    fn glog(msg: &str) {
        use std::io::Write;
        let path = config_path().with_file_name("gui.log");
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            let _ = writeln!(f, "{msg}");
        }
    }

    fn server_msg_name(m: &ServerMessage) -> String {
        match m {
            ServerMessage::SetReplacements { replacements } => {
                format!("SetReplacements({})", replacements.len())
            }
            ServerMessage::SetFlags { .. } => "SetFlags".into(),
            ServerMessage::SetLogging { .. } => "SetLogging".into(),
            ServerMessage::SetTestPattern { enabled } => format!("SetTestPattern({enabled})"),
            ServerMessage::Reload => "Reload".into(),
            ServerMessage::Bye => "Bye".into(),
            ServerMessage::Welcome { .. } => "Welcome".into(),
        }
    }

    /// True if `path` is a 32-bit (i386) PE image. The game is 32-bit, so a
    /// 64-bit DLL (e.g. the host `target\debug|release` build) must never be used.
    fn is_32bit_dll(path: &Path) -> bool {
        let Ok(b) = std::fs::read(path) else {
            return false;
        };
        if b.len() < 0x40 || &b[0..2] != b"MZ" {
            return false;
        }
        let lfanew = u32::from_le_bytes([b[0x3C], b[0x3D], b[0x3E], b[0x3F]]) as usize;
        if lfanew + 6 > b.len() || &b[lfanew..lfanew + 4] != b"PE\0\0" {
            return false;
        }
        u16::from_le_bytes([b[lfanew + 4], b[lfanew + 5]]) == 0x014c
    }

    /// First existing **32-bit** proxy DLL: explicit path, next to the GUI exe,
    /// then the `i686-pc-windows-msvc` cargo outputs.
    fn resolve_proxy(explicit: &str) -> Option<PathBuf> {
        let mut cands: Vec<PathBuf> = Vec::new();
        if !explicit.is_empty() {
            cands.push(PathBuf::from(explicit));
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(d) = exe.parent() {
                cands.push(d.join("d3d9.dll"));
                cands.push(d.join("texmod_dx9.dll"));
            }
        }
        for rel in [
            "texmod_dx9.dll",
            r"target\i686-pc-windows-msvc\release\texmod_dx9.dll",
            r"target\i686-pc-windows-msvc\debug\texmod_dx9.dll",
        ] {
            cands.push(PathBuf::from(rel));
        }
        cands.into_iter().find(|p| p.exists() && is_32bit_dll(p))
    }

    fn file_name(path: &Path) -> String {
        path.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    }

    fn read_package(path: &Path, enabled: bool) -> Result<LoadedPackage, String> {
        let reader = tpf::TpfReader::open_file(path).map_err(|e| e.to_string())?;
        let defs = match reader.def_text().map_err(|e| e.to_string())? {
            Some(text) => def::parse(&text).map_err(|e| e.to_string())?,
            None => {
                let mut v = Vec::new();
                for m in reader.entries().map_err(|e| e.to_string())? {
                    if let Some(hash) = DefEntry::hash_from_filename(&m.name) {
                        v.push(DefEntry { hash, path: m.name });
                    }
                }
                v
            }
        };
        Ok(LoadedPackage {
            path: path.to_path_buf(),
            name: file_name(path),
            enabled,
            defs,
        })
    }

    /// Read every enabled package's textures and build the replacement set.
    /// First package wins on hash conflicts (top of the list).
    fn build_replacements(packages: &[LoadedPackage]) -> Vec<Replacement> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for p in packages.iter().filter(|p| p.enabled) {
            let Ok(reader) = tpf::TpfReader::open_file(&p.path) else {
                continue;
            };
            for d in &p.defs {
                if !seen.insert(d.hash) {
                    continue;
                }
                let name = tpf::normalize_entry_name(&d.path);
                if let Ok(Some(entry)) = reader.read(&name) {
                    out.push(Replacement {
                        hash: d.hash,
                        name: entry.name,
                        dds: entry.data,
                    });
                }
            }
        }
        out
    }

    enum LoadMsg {
        Ok(Box<LoadedPackage>),
        Err(String),
    }

    struct App {
        mode: Mode,
        packages: Vec<LoadedPackage>,
        #[cfg(windows)]
        server: Option<texmod_host::Server>,
        status: String,
        game_exe: String,
        proxy_path: String,
        // logging options
        out_dir: String,
        format: String,
        save_all: bool,
        filter_drawn: bool,
        translucent: bool,
        replace_overlay: bool,
        log_key: u32,
        /// Debug: replace every tracked texture with a solid colour.
        test_pattern: bool,
        // build options
        def_path: String,
        build_comment: String,
        build_out: String,
        // async
        load_tx: Sender<LoadMsg>,
        load_rx: Receiver<LoadMsg>,
        apply_tx: Sender<Vec<Replacement>>,
        apply_rx: Receiver<Vec<Replacement>>,
        pending_loads: usize,
        applying: bool,
        /// A Play was requested but we're waiting for the replacement set to be
        /// built before launching the game.
        pending_play: bool,
        applied: Vec<Replacement>,
        dirty: bool,
        dirty_cfg: bool,
        last_games: usize,
        inited: bool,
    }

    impl App {
        fn new() -> Self {
            let cfg = load_config();
            let proxy_path = resolve_proxy(&cfg.proxy_path)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| cfg.proxy_path.clone());
            let (load_tx, load_rx) = channel();
            let (apply_tx, apply_rx) = channel();
            Self {
                mode: Mode::Package,
                packages: Vec::new(),
                #[cfg(windows)]
                server: None,
                status: "Ready. Add game(s) and packages, then press Play.".into(),
                game_exe: cfg.game_exe,
                proxy_path,
                out_dir: if cfg.out_dir.is_empty() {
                    std::env::current_dir()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default()
                } else {
                    cfg.out_dir
                },
                format: if cfg.format.is_empty() {
                    "dds".into()
                } else {
                    cfg.format
                },
                save_all: cfg.save_all,
                filter_drawn: cfg.filter_drawn,
                translucent: cfg.translucent,
                replace_overlay: cfg.replace_overlay,
                log_key: cfg.log_key,
                test_pattern: cfg.test_pattern,
                def_path: String::new(),
                build_comment: String::new(),
                build_out: String::new(),
                load_tx,
                load_rx,
                apply_tx,
                apply_rx,
                pending_loads: 0,
                applying: false,
                pending_play: false,
                applied: Vec::new(),
                dirty: true,
                dirty_cfg: false,
                last_games: 0,
                inited: false,
            }
        }

        fn busy(&self) -> Option<String> {
            if self.applying {
                Some("Applying mods…".into())
            } else if self.pending_loads > 0 {
                Some(format!("Loading {} package(s)…", self.pending_loads))
            } else {
                None
            }
        }

        fn config(&self) -> Config {
            Config {
                packages: self
                    .packages
                    .iter()
                    .map(|p| PackageCfg {
                        path: p.path.display().to_string(),
                        enabled: p.enabled,
                    })
                    .collect(),
                game_exe: self.game_exe.clone(),
                proxy_path: self.proxy_path.clone(),
                out_dir: self.out_dir.clone(),
                format: self.format.clone(),
                save_all: self.save_all,
                filter_drawn: self.filter_drawn,
                translucent: self.translucent,
                replace_overlay: self.replace_overlay,
                log_key: self.log_key,
                test_pattern: self.test_pattern,
            }
        }

        fn start_server(&mut self) {
            #[cfg(windows)]
            {
                if self.server.is_none() {
                    match texmod_host::Server::start(texmod_host::PIPE_NAME) {
                        Ok(s) => {
                            glog("server: listening");
                            self.server = Some(s);
                        }
                        Err(e) => {
                            glog(&format!("server: failed {e}"));
                            self.status = format!("Server failed to start: {e}");
                        }
                    }
                }
            }
        }

        fn spawn_load(&mut self, path: PathBuf, enabled: bool) {
            glog(&format!("load: start {}", file_name(&path)));
            self.pending_loads += 1;
            let tx = self.load_tx.clone();
            std::thread::spawn(move || {
                let msg = match read_package(&path, enabled) {
                    Ok(p) => LoadMsg::Ok(Box::new(p)),
                    Err(e) => LoadMsg::Err(e),
                };
                let _ = tx.send(msg);
            });
        }

        fn add_tpf(&mut self) {
            let Some(path) = rfd::FileDialog::new()
                .add_filter("TexMod package", &["tpf", "zip"])
                .pick_file()
            else {
                return;
            };
            if self.packages.iter().any(|p| p.path == path) {
                self.status = format!("{} is already loaded", path.display());
                return;
            }
            self.status = format!("Reading {}…", file_name(&path));
            self.spawn_load(path, true);
        }

        fn apply_to_games(&mut self) {
            if self.applying {
                return;
            }
            if !self.packages.iter().any(|p| p.enabled) {
                self.status = "No enabled packages to apply.".into();
                return;
            }
            let pkgs = self.packages.clone();
            let tx = self.apply_tx.clone();
            self.applying = true;
            self.status = "Reading texture data…".into();
            glog("apply: start");
            std::thread::spawn(move || {
                let set = build_replacements(&pkgs);
                let _ = tx.send(set);
            });
        }

        fn broadcast(&self, msg: ServerMessage) {
            glog(&format!("broadcast: {}", server_msg_name(&msg)));
            #[cfg(windows)]
            if let Some(s) = &self.server {
                s.broadcast(msg);
            }
            #[cfg(not(windows))]
            let _ = msg;
        }

        fn push_settings(&self) {
            self.broadcast(ServerMessage::SetLogging {
                enabled: true,
                save_all: self.save_all,
                output_dir: self.out_dir.clone(),
                format: self.format.clone(),
                log_key: self.log_key,
            });
            self.broadcast(ServerMessage::SetFlags {
                filter_drawn: self.filter_drawn,
                translucent: self.translucent,
                replace_overlay: self.replace_overlay,
            });
            self.broadcast(ServerMessage::SetTestPattern {
                enabled: self.test_pattern,
            });
        }

        fn resolve_game(&self) -> Option<PathBuf> {
            if self.game_exe.is_empty() {
                return None;
            }
            let p = PathBuf::from(&self.game_exe);
            p.exists().then_some(p)
        }

        fn pick_game(&mut self) {
            if let Some(f) = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
            {
                self.game_exe = f.display().to_string();
                self.dirty_cfg = true;
            }
        }

        /// Copy our proxy into the game folder as `d3d9.dll`, backing up any
        /// existing file once. Kept in place (not restored on exit) so the game
        /// can also be launched normally afterwards.
        fn install_proxy(&mut self) -> Result<PathBuf, String> {
            let exe = self.resolve_game().ok_or("add a game executable first")?;
            let dir = exe.parent().ok_or("game executable has no folder")?;
            let proxy = resolve_proxy(&self.proxy_path).ok_or(
                "proxy DLL not found — build it with `cargo build -p texmod-dx9 --target i686-pc-windows-msvc`".to_string(),
            )?;
            if !is_32bit_dll(&proxy) {
                return Err(format!("{} is not a 32-bit DLL", proxy.display()));
            }
            self.proxy_path = proxy.display().to_string();
            self.dirty_cfg = true;

            let target = dir.join("d3d9.dll");
            if target.exists() {
                let bak = dir.join("d3d9.dll.texmod2-backup");
                if !bak.exists() {
                    std::fs::rename(&target, &bak).map_err(|e| e.to_string())?;
                }
            }
            std::fs::copy(&proxy, &target).map_err(|e| e.to_string())?;
            glog(&format!("install: ok {}", target.display()));
            Ok(target)
        }

        fn remove_proxy(&mut self) {
            let Some(exe) = self.resolve_game() else {
                self.status = "Add a game executable first.".into();
                return;
            };
            let Some(dir) = exe.parent() else { return };
            let target = dir.join("d3d9.dll");
            let bak = dir.join("d3d9.dll.texmod2-backup");
            let _ = std::fs::remove_file(&target);
            if bak.exists() {
                let _ = std::fs::rename(&bak, &target);
            }
            self.status = "Proxy removed from the game folder.".into();
        }

        fn play(&mut self) {
            if self.resolve_game().is_none() {
                self.status = "Add a game executable first (Add game…).".into();
                return;
            }
            self.start_server();
            // Build the replacement set BEFORE launching so the game receives it
            // as it boots (TexMod-style), not after its textures are already bound.
            if self.applied.is_empty() && self.packages.iter().any(|p| p.enabled) {
                self.pending_play = true;
                self.apply_to_games();
                self.status = "Preparing mods… the game will launch when ready.".into();
                return;
            }
            self.spawn_game();
        }

        fn spawn_game(&mut self) {
            let Some(exe) = self.resolve_game() else {
                self.status = "Add a game executable first (Add game…).".into();
                return;
            };
            match self.install_proxy() {
                Ok(t) => self.status = format!("Proxy installed at {}. Launching…", t.display()),
                Err(e) => {
                    self.status = format!("Install failed: {e}");
                    return;
                }
            }
            let cwd = exe.parent().unwrap_or_else(|| Path::new("."));
            match std::process::Command::new(&exe).current_dir(cwd).spawn() {
                Ok(_) => {
                    glog("play: spawned");
                    self.status = format!(
                        "Launched {}. Mods apply automatically; d3d9.dll stays installed.",
                        exe.display()
                    )
                }
                Err(e) => {
                    glog(&format!("play: spawn failed {e}"));
                    self.status = format!("Launch failed: {e}");
                }
            }
        }

        fn build_tpf(&mut self) {
            if self.def_path.is_empty() || self.build_out.is_empty() {
                self.status = "Choose a definition file and an output path.".into();
                return;
            }
            let def_file = Path::new(&self.def_path);
            let text = match std::fs::read_to_string(def_file) {
                Ok(t) => t,
                Err(e) => {
                    self.status = format!("Cannot read def: {e}");
                    return;
                }
            };
            let entries = match def::parse(&text) {
                Ok(e) => e,
                Err(e) => {
                    self.status = format!("Bad def: {e}");
                    return;
                }
            };
            let dir = def_file.parent().unwrap_or_else(|| Path::new("."));
            let comment = if self.build_comment.is_empty() {
                None
            } else {
                Some(self.build_comment.as_str())
            };
            match tpf::build_from_def(&entries, dir, comment) {
                Ok(bytes) => match std::fs::write(&self.build_out, bytes) {
                    Ok(()) => {
                        self.status =
                            format!("Built {} ({} entries)", self.build_out, entries.len())
                    }
                    Err(e) => self.status = format!("Write failed: {e}"),
                },
                Err(e) => self.status = format!("Build failed: {e}"),
            }
        }

        fn poll_async(&mut self) {
            loop {
                match self.load_rx.try_recv() {
                    Ok(LoadMsg::Ok(p)) => {
                        self.pending_loads = self.pending_loads.saturating_sub(1);
                        self.status = format!("Loaded {} ({} textures)", p.name, p.defs.len());
                        self.packages.push(*p);
                        self.dirty = true;
                        self.dirty_cfg = true;
                    }
                    Ok(LoadMsg::Err(e)) => {
                        self.pending_loads = self.pending_loads.saturating_sub(1);
                        self.status = format!("Load failed: {e}");
                    }
                    Err(_) => break,
                }
            }
            if let Ok(set) = self.apply_rx.try_recv() {
                self.applying = false;
                let n = set.len();
                glog(&format!("apply: done n={n}"));
                self.applied = set;
                self.dirty = false;
                self.broadcast(ServerMessage::SetReplacements {
                    replacements: self.applied.clone(),
                });
                self.push_settings();
                self.status = format!("Applied {n} replacements.");
                if self.pending_play {
                    self.pending_play = false;
                    self.spawn_game();
                }
            }
        }

        fn on_new_games(&mut self, count: usize) {
            if count != self.last_games {
                glog(&format!("games: {count}"));
            }
            if count > self.last_games {
                // A new game connected: push the current set (build first if needed)
                // and always push settings (test pattern works without packages).
                if !self.applied.is_empty() {
                    self.broadcast(ServerMessage::SetReplacements {
                        replacements: self.applied.clone(),
                    });
                } else if self.packages.iter().any(|p| p.enabled) {
                    self.dirty = true;
                }
                self.push_settings();
            }
            self.last_games = count;
        }

        // ---- UI -------------------------------------------------------------

        fn package_mode(&mut self, ui: &mut egui::Ui) {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Add package (.tpf/.zip)…").clicked() {
                    self.add_tpf();
                }
                if ui
                    .add_enabled(
                        self.resolve_game().is_none(),
                        egui::Button::new("Add game…"),
                    )
                    .clicked()
                {
                    self.pick_game();
                }
                let can_play = self.resolve_game().is_some();
                if ui
                    .add_enabled(can_play, egui::Button::new("Play"))
                    .clicked()
                {
                    self.play();
                }
                if ui.button("Apply now").clicked() {
                    self.apply_to_games();
                }
                if ui
                    .add_enabled(can_play, egui::Button::new("Install proxy"))
                    .clicked()
                {
                    match self.install_proxy() {
                        Ok(t) => self.status = format!("Installed {}", t.display()),
                        Err(e) => self.status = format!("Install failed: {e}"),
                    }
                }
                if ui
                    .add_enabled(can_play, egui::Button::new("Remove proxy"))
                    .clicked()
                {
                    self.remove_proxy();
                }
            });

            ui.horizontal(|ui| {
                ui.label("Game:");
                ui.text_edit_singleline(&mut self.game_exe);
            });
            ui.horizontal(|ui| {
                ui.label("Proxy:");
                ui.text_edit_singleline(&mut self.proxy_path);
            });
            if ui
                .checkbox(
                    &mut self.test_pattern,
                    "Test pattern: replace all textures with magenta",
                )
                .changed()
            {
                self.broadcast(ServerMessage::SetTestPattern {
                    enabled: self.test_pattern,
                });
                self.dirty_cfg = true;
            }

            #[cfg(windows)]
            {
                let games = self.server.as_ref().map(|s| s.games()).unwrap_or_default();
                ui.label(format!("Connected games: {}", games.len()));
                for g in &games {
                    let sel = g
                        .selection
                        .map(|(h, i, c)| format!("  |  sel {i}/{c}  0x{h:08X}"))
                        .unwrap_or_default();
                    ui.label(format!("  #{} {} (pid {}){}", g.id, g.exe, g.pid, sel));
                }
            }
            ui.separator();

            if self.packages.is_empty() {
                ui.label("No packages loaded. Add a .tpf to load its textures.");
                return;
            }

            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove: Option<usize> = None;
            let mut toggled = false;
            for (i, p) in self.packages.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut p.enabled, "").changed() {
                        toggled = true;
                    }
                    ui.label(format!("{} — {} textures", p.name, p.defs.len()));
                    if ui.small_button("^").clicked() {
                        move_up = Some(i);
                    }
                    if ui.small_button("v").clicked() {
                        move_down = Some(i);
                    }
                    if ui.small_button("x").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = move_up {
                if i > 0 {
                    self.packages.swap(i, i - 1);
                    self.dirty = true;
                    self.dirty_cfg = true;
                }
            }
            if let Some(i) = move_down {
                if i + 1 < self.packages.len() {
                    self.packages.swap(i, i + 1);
                    self.dirty = true;
                    self.dirty_cfg = true;
                }
            }
            if let Some(i) = remove {
                self.packages.remove(i);
                self.dirty = true;
                self.dirty_cfg = true;
            }
            if toggled {
                self.dirty = true;
                self.dirty_cfg = true;
            }
            ui.separator();
            ui.label("Top of the list wins when two packages replace the same texture.");
            ui.label("Press Play to launch the game; the enabled packages apply automatically.");
        }

        fn logging_mode(&mut self, ui: &mut egui::Ui) {
            ui.heading("Logging mode");
            ui.horizontal(|ui| {
                ui.label("Output folder:");
                ui.text_edit_singleline(&mut self.out_dir);
                if ui.button("Browse…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.out_dir = dir.display().to_string();
                        self.dirty_cfg = true;
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Format:");
                egui::ComboBox::from_id_salt("fmt")
                    .selected_text(self.format.clone())
                    .show_ui(ui, |ui| {
                        for f in ["dds", "png", "tga", "bmp", "jpg"] {
                            ui.selectable_value(&mut self.format, f.into(), f);
                        }
                    });
            });
            if ui
                .checkbox(&mut self.save_all, "Save all textures (as they load)")
                .changed()
            {
                self.dirty_cfg = true;
            }
            if ui
                .checkbox(&mut self.filter_drawn, "Filter to drawn textures (*)")
                .changed()
            {
                self.dirty_cfg = true;
            }
            if ui
                .checkbox(&mut self.translucent, "Translucent overlay")
                .changed()
            {
                self.dirty_cfg = true;
            }
            if ui
                .checkbox(&mut self.replace_overlay, "Replace-texture overlay")
                .changed()
            {
                self.dirty_cfg = true;
            }
            ui.horizontal(|ui| {
                ui.label("Log key (VK code, 0 = Enter):");
                if ui
                    .add(egui::DragValue::new(&mut self.log_key).range(0..=255))
                    .changed()
                {
                    self.dirty_cfg = true;
                }
            });
            ui.separator();
            ui.label("In-game keys: numpad +/- select, * filter, / reset, , reload.");
            if ui.button("Apply logging settings").clicked() {
                self.push_settings();
                self.status = "Logging settings pushed.".into();
            }
        }

        fn build_mode(&mut self, ui: &mut egui::Ui) {
            ui.heading("Build mode");
            ui.horizontal(|ui| {
                ui.label("Definition file (.log/.def):");
                ui.text_edit_singleline(&mut self.def_path);
                if ui.button("Browse…").clicked() {
                    if let Some(f) = rfd::FileDialog::new()
                        .add_filter("Definition", &["def", "log", "txt"])
                        .pick_file()
                    {
                        self.def_path = f.display().to_string();
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label("Comment:");
                ui.text_edit_singleline(&mut self.build_comment);
            });
            ui.horizontal(|ui| {
                ui.label("Output .tpf:");
                ui.text_edit_singleline(&mut self.build_out);
                if ui.button("Save as…").clicked() {
                    if let Some(f) = rfd::FileDialog::new()
                        .add_filter("TexMod package", &["tpf"])
                        .save_file()
                    {
                        self.build_out = f.display().to_string();
                    }
                }
            });
            if ui.button("Build package").clicked() {
                self.build_tpf();
            }
        }
    }

    impl eframe::App for App {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            if !self.inited {
                self.inited = true;
                self.start_server();
                let cfg = load_config();
                for pc in cfg.packages {
                    let path = PathBuf::from(&pc.path);
                    if path.exists() {
                        self.spawn_load(path, pc.enabled);
                    }
                }
            }

            self.poll_async();

            #[cfg(windows)]
            {
                let games = self.server.as_ref().map(|s| s.games()).unwrap_or_default();
                self.on_new_games(games.len());
                if !games.is_empty()
                    && !self.applying
                    && (self.dirty || self.applied.is_empty())
                    && self.packages.iter().any(|p| p.enabled)
                {
                    self.apply_to_games();
                }
            }

            if self.dirty_cfg {
                save_config(&self.config());
                self.dirty_cfg = false;
            }

            // Keep polling so a game connecting is noticed promptly even when the
            // window is idle (egui otherwise only repaints on input).
            ctx.request_repaint_after(std::time::Duration::from_millis(50));

            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("TexMod2");
                    ui.separator();
                    ui.selectable_value(&mut self.mode, Mode::Package, "Package");
                    ui.selectable_value(&mut self.mode, Mode::Logging, "Logging");
                    ui.selectable_value(&mut self.mode, Mode::Build, "Build");
                    if let Some(b) = self.busy() {
                        ui.separator();
                        ui.spinner();
                        ui.label(b);
                    }
                });
            });
            egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
                ui.label(&self.status);
            });
            egui::CentralPanel::default().show(ctx, |ui| match self.mode {
                Mode::Package => self.package_mode(ui),
                Mode::Logging => self.logging_mode(ui),
                Mode::Build => self.build_mode(ui),
            });
        }
    }

    pub fn run() -> eframe::Result<()> {
        let options = eframe::NativeOptions::default();
        eframe::run_native("TexMod2", options, Box::new(|_cc| Ok(Box::new(App::new()))))
    }
}
