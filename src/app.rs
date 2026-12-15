use crate::decode::render_script;
use crate::scr::ScrFile;
use eframe::egui;
use std::path::PathBuf;

pub struct App {
    path: Option<PathBuf>,
    status: String,
    script: Option<ScrFile>,
    decoded: String,
    filter: String,
    show_strings: bool,
    show_base_ptrs: bool,
    show_commands: bool,
    error: Option<String>,
}

impl App {
    pub fn new(initial: Option<PathBuf>) -> Self {
        let mut app = Self {
            path: None,
            status: "Open a GTA2 .SCR file to begin.".to_string(),
            script: None,
            decoded: String::new(),
            filter: String::new(),
            show_strings: true,
            show_base_ptrs: true,
            show_commands: true,
            error: None,
        };
        if let Some(p) = initial {
            app.load_path(p);
        }
        app
    }

    fn load_path(&mut self, path: PathBuf) {
        match std::fs::read(&path) {
            Ok(data) => match ScrFile::parse(&data) {
                Ok(scr) => {
                    self.decoded = render_script(&scr);
                    self.status = format!(
                        "Loaded {} ({} commands, {} strings)",
                        path.display(),
                        scr.commands.len(),
                        scr.strings.len()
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
                    self.decoded.clear();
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
            ui.label("Filter:");
            ui.text_edit_singleline(&mut self.filter);
            ui.checkbox(&mut self.show_base_ptrs, "base pointers");
            ui.checkbox(&mut self.show_strings, "strings");
            ui.checkbox(&mut self.show_commands, "commands");
            if ui.button("Copy all").clicked() {
                ui.ctx().copy_text(self.decoded.clone());
            }
        });
        ui.label(&self.status);
        if let Some(err) = &self.error {
            ui.colored_label(egui::Color32::from_rgb(220, 80, 80), err);
        }
    }

    fn filtered_text(&self) -> String {
        if self.filter.trim().is_empty()
            && self.show_base_ptrs
            && self.show_strings
            && self.show_commands
        {
            return self.decoded.clone();
        }
        let f = self.filter.to_lowercase();
        let mut out = String::new();
        let mut section = "";
        for line in self.decoded.lines() {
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
