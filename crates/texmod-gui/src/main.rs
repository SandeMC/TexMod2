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
    use std::path::{Path, PathBuf};
    use std::sync::mpsc::{channel, Receiver, Sender};

    use serde::{Deserialize, Serialize};
    use texmod_core::def::{self, DefEntry};
    use texmod_core::protocol::ServerMessage;
    use texmod_core::tpf;

    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Mode {
        Package,
        Logging,
        Build,
        Textures,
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

    #[derive(Serialize, Deserialize)]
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

    impl Default for Config {
        fn default() -> Self {
            Self {
                packages: Vec::new(),
                game_exe: String::new(),
                proxy_path: String::new(),
                out_dir: String::new(),
                format: "dds".into(),
                save_all: false,
                filter_drawn: false,
                translucent: false,
                replace_overlay: false,
                log_key: 0,
                test_pattern: false,
            }
        }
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

    /// True if `path` contains the TexMod2 proxy marker (i.e. it is our own DLL,
    /// not a game's real `d3d9.dll`).
    fn contains_marker(path: &Path) -> bool {
        const MARKER: &[u8] = b"TEXMOD2PROXYMARK";
        std::fs::read(path)
            .map(|b| b.windows(MARKER.len()).any(|w| w == MARKER))
            .unwrap_or(false)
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

    /// Human-readable name for a D3DFORMAT value.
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
        /// Explorer search filter.
        search: String,
        /// Extraction format (dds/png/bmp/tga/jpg).
        extract_format: String,
        /// Currently selected texture hash (explorer).
        selected_tex: Option<u32>,
        /// Cached thumbnails by hash (explorer grid).
        thumbs: std::collections::HashMap<u32, egui::TextureHandle>,
        /// Hashes already requested (avoid re-requesting every frame).
        requested: std::collections::HashSet<u32>,
        // async
        load_tx: Sender<LoadMsg>,
        load_rx: Receiver<LoadMsg>,
        pending_loads: usize,
        /// The greeting (packages + settings) needs re-sending.
        greeting_dirty: bool,
        /// Saved config needs writing.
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
                search: String::new(),
                extract_format: "dds".into(),
                selected_tex: None,
                thumbs: std::collections::HashMap::new(),
                requested: std::collections::HashSet::new(),
                load_tx,
                load_rx,
                pending_loads: 0,
                greeting_dirty: true,
                dirty_cfg: false,
                last_games: 0,
                inited: false,
            }
        }

        fn busy(&self) -> Option<String> {
            if self.pending_loads > 0 {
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

        /// Build the greeting (enabled package paths + settings) and hand it to
        /// the server so every game gets it right after `Welcome` — before it
        /// binds textures — as well as broadcasting it to already-connected games.
        fn refresh_greeting(&self) {
            let paths: Vec<String> = self
                .packages
                .iter()
                .filter(|p| p.enabled)
                .map(|p| p.path.display().to_string())
                .collect();
            let msgs = vec![
                ServerMessage::SetPackages { paths },
                ServerMessage::SetLogging {
                    enabled: true,
                    save_all: self.save_all,
                    output_dir: self.out_dir.clone(),
                    format: self.format.clone(),
                    log_key: self.log_key,
                },
                ServerMessage::SetFlags {
                    filter_drawn: self.filter_drawn,
                    translucent: self.translucent,
                    replace_overlay: self.replace_overlay,
                },
                ServerMessage::SetTestPattern {
                    enabled: self.test_pattern,
                },
            ];
            glog("greeting: update");
            #[cfg(windows)]
            if let Some(s) = &self.server {
                s.set_greeting(msgs.clone());
                for m in msgs {
                    s.broadcast(m);
                }
            }
            #[cfg(not(windows))]
            let _ = msgs;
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
            let bak = dir.join("d3d9.dll.texmod2-backup");
            if target.exists() && !contains_marker(&target) && !bak.exists() {
                std::fs::rename(&target, &bak).map_err(|e| e.to_string())?;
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
            // Make sure the server will greet the game with the current packages.
            self.refresh_greeting();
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
                        self.greeting_dirty = true;
                        self.dirty_cfg = true;
                    }
                    Ok(LoadMsg::Err(e)) => {
                        self.pending_loads = self.pending_loads.saturating_sub(1);
                        self.status = format!("Load failed: {e}");
                    }
                    Err(_) => break,
                }
            }
        }

        fn on_new_games(&mut self, count: usize) {
            if count != self.last_games {
                glog(&format!("games: {count}"));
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
                    self.refresh_greeting();
                    self.status = "Re-sent packages and settings.".into();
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
                    "Test pattern: replace all textures with checkerboard",
                )
                .changed()
            {
                self.greeting_dirty = true;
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
                    self.greeting_dirty = true;
                    self.dirty_cfg = true;
                }
            }
            if let Some(i) = move_down {
                if i + 1 < self.packages.len() {
                    self.packages.swap(i, i + 1);
                    self.greeting_dirty = true;
                    self.dirty_cfg = true;
                }
            }
            if let Some(i) = remove {
                self.packages.remove(i);
                self.greeting_dirty = true;
                self.dirty_cfg = true;
            }
            if toggled {
                self.greeting_dirty = true;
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
                self.refresh_greeting();
                self.status = "Logging settings pushed.".into();
            }
        }

        /// Send a message to all connected games.
        fn send_to_games(&self, msg: ServerMessage) {
            #[cfg(windows)]
            if let Some(s) = &self.server {
                s.broadcast(msg);
            }
            #[cfg(not(windows))]
            let _ = msg;
        }

        fn textures_mode(&mut self, ui: &mut egui::Ui) {
            #[cfg(windows)]
            {
                let games = self.server.as_ref().map(|s| s.games()).unwrap_or_default();
                let Some(game) = games.first().cloned() else {
                    ui.label("No game connected. Press Play.");
                    return;
                };
                let texs = self
                    .server
                    .as_ref()
                    .map(|s| s.textures(game.id))
                    .unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label(format!("{} — {} textures", game.exe, texs.len()));
                    ui.label("Search:");
                    ui.text_edit_singleline(&mut self.search);
                });
                let filter = self.search.to_lowercase();
                let items: Vec<(u32, u32, u32, u32)> = texs
                    .iter()
                    .copied()
                    .filter(|(hash, w, h, _)| {
                        filter.is_empty()
                            || format!("0x{hash:08X}").to_lowercase().contains(&filter)
                            || format!("{w}x{h}").contains(&filter)
                    })
                    .collect();

                let mut clicked: Option<u32> = None;
                let avail_h = ui.available_height();
                ui.columns(2, |cols| {
                    // Left: explorer grid (virtualized).
                    let cell = 84.0;
                    let ncols = ((cols[0].available_width() / cell).floor() as usize).max(1);
                    let rows = items.len().div_ceil(ncols);
                    egui::ScrollArea::vertical()
                        .id_salt("texgrid")
                        .auto_shrink([false, false])
                        .max_height(avail_h)
                        .show_rows(&mut cols[0], cell, rows, |ui, range| {
                            for row in range {
                                ui.horizontal(|ui| {
                                    for col in 0..ncols {
                                        let i = row * ncols + col;
                                        if i >= items.len() {
                                            break;
                                        }
                                        let (hash, w, h, fmt) = items[i];
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(cell - 6.0, cell - 6.0),
                                            egui::Sense::click(),
                                        );
                                        if let Some(tex) = self.thumbs.get(&hash) {
                                            let s = ((rect.width() - 8.0) / w.max(1) as f32)
                                                .min((rect.height() - 8.0) / h.max(1) as f32);
                                            let size = egui::vec2(w as f32 * s, h as f32 * s);
                                            let ir =
                                                egui::Rect::from_center_size(rect.center(), size);
                                            ui.painter().image(
                                                tex.id(),
                                                ir,
                                                egui::Rect::from_min_max(
                                                    egui::pos2(0.0, 0.0),
                                                    egui::pos2(1.0, 1.0),
                                                ),
                                                egui::Color32::WHITE,
                                            );
                                        } else {
                                            ui.painter().rect_filled(
                                                rect,
                                                3.0,
                                                egui::Color32::from_gray(45),
                                            );
                                            if self.requested.insert(hash) {
                                                self.send_to_games(
                                                    ServerMessage::RequestThumbnail { hash },
                                                );
                                            }
                                        }
                                        if self.selected_tex == Some(hash) {
                                            ui.painter().rect_stroke(
                                                rect,
                                                3.0,
                                                egui::Stroke::new(2.0_f32, egui::Color32::GREEN),
                                            );
                                        }
                                        let resp = resp.on_hover_text(format!(
                                            "0x{hash:08X}  {w}x{h}  {}",
                                            fmt_name(fmt)
                                        ));
                                        if resp.hovered() {
                                            ui.painter().rect_stroke(
                                                rect,
                                                3.0,
                                                egui::Stroke::new(
                                                    1.0_f32,
                                                    egui::Color32::LIGHT_BLUE,
                                                ),
                                            );
                                        }
                                        if resp.clicked() {
                                            clicked = Some(hash);
                                        }
                                    }
                                });
                            }
                        });

                    // Right: preview + extraction controls.
                    let ui = &mut cols[1];
                    if let Some(hash) = self.selected_tex {
                        let dims = items.iter().find(|t| t.0 == hash).copied();
                        let idx = texs
                            .iter()
                            .position(|t| t.0 == hash)
                            .map(|i| i + 1)
                            .unwrap_or(0);
                        if let Some(tex) = self.thumbs.get(&hash) {
                            let (w, h) = dims
                                .map(|t| (t.1.max(1) as f32, t.2.max(1) as f32))
                                .unwrap_or((1.0, 1.0));
                            let s = (256.0 / w.max(h)).clamp(0.1, 1.0);
                            ui.image((tex.id(), egui::vec2(w * s, h * s)));
                        } else {
                            ui.allocate_space(egui::vec2(256.0, 256.0));
                        }
                        ui.label(egui::RichText::new(format!("0x{hash:08X}")).strong());
                        if let Some((_, w, h, fmt)) = dims {
                            ui.label(format!("{w}x{h}  {}", fmt_name(fmt)));
                        }
                        ui.label(format!("detected #{idx} of {}", texs.len()));
                    } else {
                        ui.label("Click a texture to preview it.");
                    }
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.label("Format:");
                        egui::ComboBox::from_id_salt("xfmt")
                            .selected_text(self.extract_format.clone())
                            .show_ui(ui, |ui| {
                                for f in ["dds", "png", "bmp", "tga", "jpg"] {
                                    ui.selectable_value(&mut self.extract_format, f.into(), f);
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.label("Folder:");
                        ui.text_edit_singleline(&mut self.out_dir);
                    });
                    if ui.button("Browse…").clicked() {
                        if let Some(d) = rfd::FileDialog::new().pick_folder() {
                            self.out_dir = d.display().to_string();
                            self.dirty_cfg = true;
                        }
                    }
                    let has_sel = self.selected_tex.is_some();
                    if ui
                        .add_enabled(has_sel, egui::Button::new("Extract selected"))
                        .clicked()
                    {
                        if let Some(hash) = self.selected_tex {
                            self.send_to_games(ServerMessage::SaveTexture {
                                hash,
                                format: self.extract_format.clone(),
                                dir: self.out_dir.clone(),
                            });
                            self.status =
                                format!("Extracting 0x{hash:08X}.{}", self.extract_format);
                        }
                    }
                    if ui.button("Extract all (filtered)").clicked() {
                        self.send_to_games(ServerMessage::SaveAll {
                            format: self.extract_format.clone(),
                            dir: self.out_dir.clone(),
                        });
                        self.status = "Extracting all textures…".into();
                    }
                });

                if let Some(hash) = clicked {
                    self.selected_tex = Some(hash);
                    if !self.thumbs.contains_key(&hash) && self.requested.insert(hash) {
                        self.send_to_games(ServerMessage::RequestThumbnail { hash });
                    }
                    self.status = format!("Selected 0x{hash:08X}");
                }
            }
            #[cfg(not(windows))]
            ui.label("The texture explorer is Windows-only in v1.");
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
                while let Some((hash, w, h, rgba)) =
                    self.server.as_ref().and_then(|s| s.take_thumbnail())
                {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("tex_{hash:08X}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.thumbs.insert(hash, tex);
                }
            }

            #[cfg(windows)]
            {
                let games = self.server.as_ref().map(|s| s.games()).unwrap_or_default();
                self.on_new_games(games.len());
            }

            if self.greeting_dirty {
                self.refresh_greeting();
                self.greeting_dirty = false;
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
                    ui.selectable_value(&mut self.mode, Mode::Textures, "Textures");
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
                Mode::Textures => self.textures_mode(ui),
            });
        }
    }

    pub fn run() -> eframe::Result<()> {
        let options = eframe::NativeOptions::default();
        eframe::run_native("TexMod2", options, Box::new(|_cc| Ok(Box::new(App::new()))))
    }
}
