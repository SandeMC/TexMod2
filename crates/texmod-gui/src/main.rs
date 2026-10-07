//! TexMod2 desktop GUI (egui/eframe): Package / Logging / Build modes.
//!
//! Built behind the `gui` feature so the default workspace build stays light:
//!
//! ```sh
//! cargo build -p texmod-gui --features gui
//! ```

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
    use texmod_core::package::{Package, PackageEntry};
    use texmod_core::protocol::ServerMessage;

    #[derive(PartialEq, Eq, Clone, Copy)]
    enum Mode {
        Package,
        Logging,
        Build,
    }

    struct LoadedPackage {
        name: String,
        comment: Option<String>,
        enabled: bool,
        entries: Vec<PackageEntry>,
    }

    struct App {
        mode: Mode,
        packages: Vec<LoadedPackage>,
        #[cfg(windows)]
        server: Option<texmod_host::Server>,
        status: String,
        // Logging options
        out_dir: String,
        format: String,
        save_all: bool,
        filter_drawn: bool,
        translucent: bool,
        replace_overlay: bool,
        /// Log key virtual-key code (0 = Enter).
        log_key: u32,
        // Build options
        def_path: String,
        build_comment: String,
        build_out: String,
        // Launch
        proxy_path: String,
    }

    impl Default for App {
        fn default() -> Self {
            Self {
                mode: Mode::Package,
                packages: Vec::new(),
                #[cfg(windows)]
                server: None,
                status: "Ready. Load a .tpf, then start the server and run a game.".into(),
                out_dir: std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                format: "dds".into(),
                save_all: false,
                filter_drawn: false,
                translucent: false,
                replace_overlay: true,
                log_key: 0,
                def_path: String::new(),
                build_comment: String::new(),
                build_out: String::new(),
                proxy_path: "texmod_dx9.dll".into(),
            }
        }
    }

    impl App {
        fn start_server(&mut self) {
            #[cfg(windows)]
            {
                match texmod_host::Server::start(texmod_host::PIPE_NAME) {
                    Ok(s) => {
                        self.server = Some(s);
                        self.status = format!(
                            "Server listening on \\\\.\\pipe\\{}",
                            texmod_host::PIPE_NAME
                        );
                    }
                    Err(e) => self.status = format!("Failed to start server: {e}"),
                }
            }
            #[cfg(not(windows))]
            {
                self.status = "Server transport is Windows-only in v1.".into();
            }
        }

        fn add_tpf(&mut self) {
            let Some(path) = rfd::FileDialog::new()
                .add_filter("TexMod package", &["tpf", "zip"])
                .pick_file()
            else {
                return;
            };
            match Package::from_tpf(&path) {
                Ok(pkg) => {
                    self.status =
                        format!("Loaded {} ({} textures)", path.display(), pkg.entries.len());
                    self.packages.push(LoadedPackage {
                        name: path
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string()),
                        comment: pkg.comment,
                        enabled: true,
                        entries: pkg.entries,
                    });
                }
                Err(e) => self.status = format!("Failed to load {}: {e}", path.display()),
            }
        }

        fn enabled_packages(&self) -> Vec<Package> {
            self.packages
                .iter()
                .filter(|p| p.enabled)
                .map(|p| Package {
                    source: None,
                    comment: p.comment.clone(),
                    entries: p.entries.clone(),
                })
                .collect()
        }

        fn commit(&mut self) {
            let set = texmod_host::build_replacement_set(&self.enabled_packages());
            let n = set.len();
            #[cfg(windows)]
            if let Some(s) = &self.server {
                s.broadcast(ServerMessage::SetReplacements { replacements: set });
            }
            self.status = format!("Committed {n} replacements.");
        }

        fn push_logging(&mut self) {
            #[cfg(windows)]
            if let Some(s) = &self.server {
                s.broadcast(ServerMessage::SetLogging {
                    enabled: true,
                    save_all: self.save_all,
                    output_dir: self.out_dir.clone(),
                    format: self.format.clone(),
                    log_key: self.log_key,
                });
                s.broadcast(ServerMessage::SetFlags {
                    filter_drawn: self.filter_drawn,
                    translucent: self.translucent,
                    replace_overlay: self.replace_overlay,
                });
            }
            self.status = "Logging settings pushed.".into();
        }

        fn build_tpf(&mut self) {
            if self.def_path.is_empty() || self.build_out.is_empty() {
                self.status = "Choose a definition file and an output path.".into();
                return;
            }
            let def_file = std::path::Path::new(&self.def_path);
            let text = match std::fs::read_to_string(def_file) {
                Ok(t) => t,
                Err(e) => {
                    self.status = format!("Cannot read def: {e}");
                    return;
                }
            };
            let entries = match texmod_core::def::parse(&text) {
                Ok(e) => e,
                Err(e) => {
                    self.status = format!("Bad def: {e}");
                    return;
                }
            };
            let dir = def_file
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let comment = if self.build_comment.is_empty() {
                None
            } else {
                Some(self.build_comment.as_str())
            };
            match texmod_core::tpf::build_from_def(&entries, dir, comment) {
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

        fn launch_game(&mut self) {
            let Some(exe) = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
            else {
                return;
            };
            let proxy = std::path::PathBuf::from(&self.proxy_path);
            if !proxy.exists() {
                self.status = format!(
                    "Proxy DLL not found: {} (build it with `cargo build -p texmod-dx9`)",
                    proxy.display()
                );
                return;
            }
            match texmod_host::launcher::launch_with_proxy(&exe, &[], &proxy, "d3d9.dll") {
                Ok(mut l) => {
                    self.status = format!("Launched {} with proxy installed.", exe.display());
                    std::thread::spawn(move || {
                        let _ = l.wait_and_restore();
                    });
                }
                Err(e) => self.status = format!("Launch failed: {e}"),
            }
        }

        fn package_mode(&mut self, ui: &mut egui::Ui) {
            ui.horizontal(|ui| {
                if ui.button("Add .tpf/.zip…").clicked() {
                    self.add_tpf();
                }
                if ui.button("Start server").clicked() {
                    self.start_server();
                }
                if ui.button("Commit to games").clicked() {
                    self.commit();
                }
            });
            ui.horizontal(|ui| {
                ui.label("Proxy DLL:");
                ui.text_edit_singleline(&mut self.proxy_path);
                if ui.button("Launch game…").clicked() {
                    self.launch_game();
                }
            });
            ui.separator();

            #[cfg(windows)]
            if let Some(server) = &self.server {
                let games = server.games();
                ui.label(format!("Connected games: {}", games.len()));
                for g in games {
                    let sel = g
                        .selection
                        .map(|(h, i, c)| format!("  |  sel {i}/{c}  0x{h:08X}"))
                        .unwrap_or_default();
                    ui.label(format!("  #{} {} (pid {}){}", g.id, g.exe, g.pid, sel));
                }
                ui.separator();
            }

            if self.packages.is_empty() {
                ui.label("No packages loaded.");
                return;
            }

            let mut move_up: Option<usize> = None;
            let mut move_down: Option<usize> = None;
            let mut remove: Option<usize> = None;
            for (i, p) in self.packages.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut p.enabled, "");
                    ui.label(format!("{} — {} textures", p.name, p.entries.len()));
                    if let Some(c) = &p.comment {
                        ui.label(egui::RichText::new(c).weak());
                    }
                    if ui.small_button("↑").clicked() {
                        move_up = Some(i);
                    }
                    if ui.small_button("↓").clicked() {
                        move_down = Some(i);
                    }
                    if ui.small_button("✕").clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = move_up {
                if i > 0 {
                    self.packages.swap(i, i - 1);
                }
            }
            if let Some(i) = move_down {
                if i + 1 < self.packages.len() {
                    self.packages.swap(i, i + 1);
                }
            }
            if let Some(i) = remove {
                self.packages.remove(i);
            }
            ui.separator();
            ui.label("Top of the list wins when two packages replace the same texture.");
        }

        fn logging_mode(&mut self, ui: &mut egui::Ui) {
            ui.heading("Logging mode");
            ui.horizontal(|ui| {
                ui.label("Output folder:");
                ui.text_edit_singleline(&mut self.out_dir);
                if ui.button("Browse…").clicked() {
                    if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                        self.out_dir = dir.display().to_string();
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
            ui.checkbox(&mut self.save_all, "Save all textures (as they load)");
            ui.checkbox(&mut self.filter_drawn, "Filter to drawn textures (*)");
            ui.checkbox(&mut self.translucent, "Translucent overlay");
            ui.checkbox(&mut self.replace_overlay, "Replace-texture overlay");
            ui.horizontal(|ui| {
                ui.label("Log key (VK code, 0 = Enter):");
                ui.add(egui::DragValue::new(&mut self.log_key).range(0..=255));
            });
            ui.separator();
            ui.label("In-game keys: numpad +/- select, * filter, / reset, , reload.");
            if ui.button("Apply logging settings").clicked() {
                self.push_logging();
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
            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("TexMod2");
                    ui.separator();
                    ui.selectable_value(&mut self.mode, Mode::Package, "Package");
                    ui.selectable_value(&mut self.mode, Mode::Logging, "Logging");
                    ui.selectable_value(&mut self.mode, Mode::Build, "Build");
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
        eframe::run_native(
            "TexMod2",
            options,
            Box::new(|_cc| Ok(Box::<App>::default())),
        )
    }
}
