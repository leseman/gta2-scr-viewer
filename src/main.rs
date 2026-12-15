mod app;
mod decode;
mod decompile;
mod highlight;
mod model_names;
mod opcodes;
mod scr;

use std::path::PathBuf;

fn main() -> eframe::Result {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let mut base_path: Option<PathBuf> = None;
    let mut filtered: Vec<std::ffi::OsString> = Vec::new();
    let mut iter = raw_args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--base" {
            base_path = iter.next().map(PathBuf::from);
        } else {
            filtered.push(arg.clone());
        }
    }
    let dump = filtered.iter().any(|a| a == "--dump" || a == "-d");
    let decompile = filtered.iter().any(|a| a == "--decompile" || a == "-c");
    let initial_path = filtered
        .into_iter()
        .find(|a| a != "--dump" && a != "-d" && a != "--decompile" && a != "-c")
        .map(PathBuf::from);

    if dump || decompile {
        match initial_path {
            Some(path) => match std::fs::read(&path) {
                Ok(data) => match scr::ScrFile::parse(&data) {
                    Ok(mut script) => {
                        if script.is_mission {
                            let resolved_base = base_path
                                .clone()
                                .or_else(|| scr::ScrFile::sibling_base_path(&path));
                            if let Some(base_file) = resolved_base {
                                match std::fs::read(&base_file)
                                    .ok()
                                    .and_then(|d| scr::ScrFile::parse(&d).ok())
                                {
                                    Some(base) if !base.is_mission => {
                                        decompile::merge_base_names(&mut script, &base);
                                    }
                                    _ => eprintln!(
                                        "Warning: ignoring unusable base script {}",
                                        base_file.display()
                                    ),
                                }
                            }
                        }
                        if decompile {
                            print!("{}", decompile::render_code(&script));
                        } else {
                            print!("{}", decode::render_script(&script));
                        }
                        return Ok(());
                    }
                    Err(e) => {
                        eprintln!("Failed to parse {}: {}", path.display(), e);
                        std::process::exit(1);
                    }
                },
                Err(e) => {
                    eprintln!("Failed to read {}: {}", path.display(), e);
                    std::process::exit(1);
                }
            },
            None => {
                eprintln!("Usage: gta-scr-viewer --dump <file.scr> [--base <base.scr>]");
                eprintln!("       gta-scr-viewer --decompile <file.scr> [--base <base.scr>]");
                std::process::exit(1);
            }
        }
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "GTA2 SCR Viewer",
        options,
        Box::new(move |cc| {
            // Syntax colours in the decompiled view assume a dark editor theme.
            cc.egui_ctx.set_visuals(eframe::egui::Visuals::dark());
            Ok(Box::new(app::App::new(initial_path)))
        }),
    )
}
