#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use eframe::egui;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if synthism::app_identity::is_register_identity_arg(&args) {
        synthism::app_identity::init();
        return;
    }

    // Claim the AppUserModelID before any window is created so the Windows
    // media flyout resolves the Start Menu shortcut and shows "Synthism".
    synthism::app_identity::init();

    let db_path = match args.into_iter().next() {
        Some(arg) if !arg.starts_with('-') => PathBuf::from(arg),
        _ => synthism::config::default_db_path(),
    };

    let app_icon = image::load_from_memory(include_bytes!("../assets/logo-rounded.png"))
        .expect("bundled app logo must be a valid image")
        .to_rgba8();
    let icon = egui::IconData {
        rgba: app_icon.as_raw().clone(),
        width: app_icon.width(),
        height: app_icon.height(),
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([980.0, 620.0])
            .with_title("Synthism")
            .with_icon(icon),
        ..Default::default()
    };

    let result = eframe::run_native(
        "Synthism",
        options,
        Box::new(move |cc| {
            let app = synthism::app::SynthismApp::new(cc, db_path.clone())
                .map_err(|err| format!("{err:#}"))?;
            Ok(Box::new(app))
        }),
    );

    if let Err(err) = result {
        // A windowed build has no console, so surface startup failures in a
        // dialog instead of losing them.
        rfd::MessageDialog::new()
            .set_title("Synthism")
            .set_description(format!("Synthism could not start:\n\n{err}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        std::process::exit(1);
    }
}
