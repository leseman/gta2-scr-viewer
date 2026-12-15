use crate::decode::render_script;
use crate::decompile::render_code;
use crate::scr::ScrFile;
use eframe::egui;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Listing,
    Decompiled,
}

pub struct App {
    path: Option<PathBuf>,
    status: String,
    script: Option<ScrFile>,
    listing: String,
    decompiled: String,
    view_mode: ViewMode,
    filter: String,
    show_strings: bool,
    show_base_ptrs: bool,
    show_commands: bool,
    error: Option<String>,
    job_cache: Option<(u64, egui::text::LayoutJob)>,
}

impl App {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self {
            path: None,
            status: "Open a GTA2 .SCR file to begin.".to_string(),
            script: None,
            listing: String::new(),
            decompiled: String::new(),
            view_mode: ViewMode::Listing,
            filter: String::new(),
            show_strings: true,
            show_base_ptrs: true,
            show_commands: true,
            error: None,
            job_cache: None,
        };
        if let Some(p) = initial {
            app.load_path(p);
        }
        app
    }

    fn load_path(&mut self, path: PathBuf) {
        match std::fs::read(&path) {
            Ok(data) => match ScrFile::parse(&data) {
                Ok(mut scr) => {
                    let mut base_note = String::new();
                    if scr.is_mission {
                        if let Some(base_path) = ScrFile::sibling_base_path(&path) {
                            if let Ok(base_data) = std::fs::read(&base_path) {
                                if let Ok(base) = ScrFile::parse(&base_data) {
                                    if !base.is_mission {
                                        crate::decompile::merge_base_names(&mut scr, &base);
                                        base_note =
                                            format!(" (names from {})", base_path.display());
                                    }
                                }
                            }
                        }
                    }
                    self.listing = render_script(&scr);
                    self.decompiled = render_code(&scr);
                    self.status = format!(
                        "Loaded {} ({} commands, {} strings){}",
                        path.display(),
                        scr.commands.len(),
                        scr.strings.len(),
                        base_note
                    );
                    self.path = Some(path);
                    self.script = Some(scr);
                    self.error = None;
                }
                Err(e) => {
                    self.error = Some(e.clone());
                    self.status = format!("Failed to parse {}: {}", path.display(), e);
                    self.path = Some(path);
                    self.script = None;
                    self.listing.clear();
                    self.decompiled.clear();
                }
            },
            Err(e) => {
                self.error = Some(e.to_string());
                self.status = format!("Failed to read {}: {}", path.display(), e);
            }
        }
    }

    fn open_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("GTA2 Script", &["scr", "SCR"])
            .pick_file()
        {
            self.load_path(path);
        }
    }

    fn ui_top(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Open .SCR...").clicked() {
                self.open_dialog();
            }
            if let Some(p) = &self.path {
                ui.label(p.display().to_string());
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("View:");
            ui.radio_value(&mut self.view_mode, ViewMode::Listing, "Raw listing");
            ui.radio_value(&mut self.view_mode, ViewMode::Decompiled, "Decompiled code");
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Filter:");
            ui.text_edit_singleline(&mut self.filter);
            if self.view_mode == ViewMode::Listing {
                ui.checkbox(&mut self.show_base_ptrs, "base pointers");
                ui.checkbox(&mut self.show_strings, "strings");
                ui.checkbox(&mut self.show_commands, "commands");
            }
            if ui.button("Copy shown").clicked() {
                ui.ctx().copy_text(self.filtered_text());
            }
        });
        ui.label(&self.status);
        if let Some(err) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(220, 80, 80), err);
        }
    }

    fn decompiled_job(&mut self, text: &str) -> egui::text::LayoutJob {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let hash = hasher.finish();
        if let Some((cached_hash, job)) = &self.job_cache {
            if *cached_hash == hash {
                return job.clone();
            }
        }
        let job = crate::highlight::build_job(text);
        self.job_cache = Some((hash, job.clone()));
        job
    }

    fn filtered_text(&self) -> String {
        let source = match self.view_mode {
            ViewMode::Listing => self.listing.as_str(),
            ViewMode::Decompiled => self.decompiled.as_str(),
        };
        let f = self.filter.trim().to_lowercase();
        if f.is_empty() && self.view_mode == ViewMode::Decompiled {
            return source.to_string();
        }
        if f.is_empty() && self.show_base_ptrs && self.show_strings && self.show_commands {
            return source.to_string();
        }

        let mut out = String::new();
        let mut section = "";
        for line in source.lines() {
            if self.view_mode == ViewMode::Listing {
                if line.starts_with("// --- Base pointers") {
                    section = "ptr";
                } else if line.starts_with("// --- String table") {
                    section = "str";
                } else if line.starts_with("// --- Commands") {
                    section = "cmd";
                }

                let section_ok = match section {
                    "ptr" => self.show_base_ptrs,
                    "str" => self.show_strings,
                    "cmd" => self.show_commands,
                    _ => true,
                };
                if !section_ok {
                    continue;
                }
            }
            if !f.is_empty() && !line.to_lowercase().contains(&f) {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.ui_top(ui);
        ui.separator();
        if self.script.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label("No script loaded. Use Open .SCR... to load a GTA2 script file.");
            });
            return;
        }
        let text = self.filtered_text();
        if self.view_mode == ViewMode::Decompiled {
            let job = self.decompiled_job(&text);
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.label(job);
                });
            return;
        }
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut s = text;
                ui.add(
                    egui::TextEdit::multiline(&mut s)
                        .font(egui::TextStyle::Monospace)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .lock_focus(false),
                );
            });
    }
}
