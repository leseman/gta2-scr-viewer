mod app;
mod decode;
mod decompile;
mod highlight;
mod model_names;
mod opcodes;
mod scr;

use std::path::PathBuf;

fn main() -> eframe::Result {
    let mut args = std::env::args_os().skip(1);
    let dump = std::env::args_os().any(|a| a == "--dump" || a == "-d");
    let decompile = std::env::args_os().any(|a| a == "--decompile" || a == "-c");
    let initial_path = args
        .find(|a| a != "--dump" && a != "-d" && a != "--decompile" && a != "-c")
        .map(PathBuf::from);

    if dump || decompile {
        match initial_path {
            Some(path) => match std::fs::read(&path) {
                Ok(data) => match scr::ScrFile::parse(&data) {
                    Ok(script) => {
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
                eprintln!("Usage: gta-scr-viewer --dump <file.scr>");
                eprintln!("       gta-scr-viewer --decompile <file.scr>");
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
