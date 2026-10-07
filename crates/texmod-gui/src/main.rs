//! TexMod2 desktop GUI.
//!
//! The real egui/eframe application lives behind the `gui` feature so the
//! default workspace build stays light and cross-platform. Build it with:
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
    use texmod_core::package::Package;

    #[derive(Default)]
    struct TexMod2App {
        packages: Vec<Package>,
        status: String,
    }

    impl eframe::App for TexMod2App {
        fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.heading("TexMod2");
                ui.separator();
                ui.label(egui::RichText::new("Package / Logging / Build modes — scaffold").weak());
                ui.add_space(8.0);
                if ui.button("Add .tpf package…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("TexMod package", &["tpf", "zip"])
                        .pick_file()
                    {
                        match Package::from_tpf(&path) {
                            Ok(pkg) => {
                                self.status = format!(
                                    "loaded {} ({} textures)",
                                    path.display(),
                                    pkg.entries.len()
                                );
                                self.packages.push(pkg);
                            }
                            Err(e) => self.status = format!("failed: {e}"),
                        }
                    }
                }
                for (i, p) in self.packages.iter().enumerate() {
                    ui.label(format!(
                        "{i}: {} — {} textures{}",
                        p.source
                            .as_ref()
                            .map(|x| x.display().to_string())
                            .unwrap_or_else(|| "<memory>".into()),
                        p.entries.len(),
                        p.comment
                            .as_ref()
                            .map(|c| format!(" — {c}"))
                            .unwrap_or_default()
                    ));
                }
                ui.add_space(8.0);
                ui.label(&self.status);
            });
        }
    }

    pub fn run() -> eframe::Result<()> {
        let options = eframe::NativeOptions::default();
        eframe::run_native(
            "TexMod2",
            options,
            Box::new(|_cc| Ok(Box::<TexMod2App>::default())),
        )
    }
}
