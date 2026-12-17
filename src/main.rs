//! Oxipane: a two-pane file manager in the spirit of Total Commander that
//! follows the HyDE wallbash theme like Oxitrunk and Oxivault, and takes
//! SFTP/FTP passwords from Oxivault.

mod app;
mod apps;
mod fs;
mod sysfont;
mod theme;
mod trash;
mod vault;
mod views;

use std::path::PathBuf;

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// A file in Oxipane's config folder (XDG_CONFIG_HOME or the home config folder).
pub fn config_file(name: &str) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("oxipane").join(name)
}

const USAGE: &str = "usage:\n  oxipane [left-folder] [right-folder]\n  oxipane --screenshot <file.png>   draw the window, save it as PNG, exit";

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let shot = args.iter().position(|a| a == "--screenshot").and_then(|k| args.get(k + 1)).map(PathBuf::from);
    let folders: Vec<String> = if shot.is_some() { vec![] } else { args.iter().filter(|a| !a.starts_with("--")).cloned().collect() };
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Oxipane")
        .with_app_id(env!("CARGO_PKG_NAME"))
        .with_inner_size([1400.0, 860.0])
        .with_min_inner_size([900.0, 520.0])
        .with_icon(std::sync::Arc::new(eframe::icon_data::from_png_bytes(include_bytes!("../oxipane.png")).unwrap_or_default()));
    if shot.is_some() {
        // A check takes the picture without taking focus from what you're doing.
        viewport = viewport.with_active(false);
        #[cfg(windows)]
        {
            viewport = viewport.with_window_level(eframe::egui::WindowLevel::AlwaysOnBottom);
        }
    }
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(env!("CARGO_PKG_NAME"), options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, shot, folders)))))
}
