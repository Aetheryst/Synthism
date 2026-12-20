#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, RichText, Rounding, TextureHandle, Vec2,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APP_VERSION: &str = "0.4.0";

const SYNTHISM_EXE: &[u8] = include_bytes!("../../target/release/synthism.exe");
const LOGO_JPG: &[u8] = include_bytes!("../../assets/logo.jpg");

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([520.0, 400.0])
            .with_resizable(false)
            .with_title("Synthism v0.4.0 Setup"),
        ..Default::default()
    };

    eframe::run_native(
        "Synthism Setup",
        options,
        Box::new(|cc| Ok(Box::new(SetupApp::new(cc)))),
    )
}

enum InstallState {
    Ready,
    Done(PathBuf),
    Error(String),
}

struct SetupApp {
    install_dir: String,
    desktop_shortcut: bool,
    start_menu_shortcut: bool,
    launch_after: bool,
    state: InstallState,
    logo: Option<TextureHandle>,
    /// `true` when an existing Synthism install was found and will be updated
    /// in place instead of creating a second copy.
    updating: bool,
    /// Version reported by the previous installation, when available.
    existing_version: Option<String>,
}

impl SetupApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(16, 15, 24);
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(26, 24, 38);
        cc.egui_ctx.set_visuals(visuals);

        let logo = image::load_from_memory(LOGO_JPG).ok().map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color_image = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            cc.egui_ctx
                .load_texture("setup_logo", color_image, egui::TextureOptions::LINEAR)
        });

        let default_dir = default_install_dir();

        // If Synthism is already installed, default to updating that copy and
        // keep the shortcut choices from the previous install. This avoids
        // ending up with two copies and two "Synthism" entries in Apps.
        let existing = detect_existing_install();
        let updating = existing.is_some();
        let (install_dir, existing_version) = match existing {
            Some((dir, version)) => (dir.display().to_string(), version),
            None => (default_dir.display().to_string(), None),
        };
        let desktop_shortcut = !updating
            || desktop_shortcut_path()
                .map(|path| path.is_file())
                .unwrap_or(false);
        let start_menu_shortcut = !updating
            || start_menu_shortcut_path()
                .map(|path| path.is_file())
                .unwrap_or(false);

        Self {
            install_dir,
            desktop_shortcut,
            start_menu_shortcut,
            launch_after: true,
            state: InstallState::Ready,
            logo,
            updating,
            existing_version,
        }
    }

    fn run_install(&mut self) {
        let target = PathBuf::from(self.install_dir.trim());
        if target.as_os_str().is_empty() {
            self.state = InstallState::Error("Please choose an installation folder.".into());
            return;
        }

        match install_to(
            &target,
            self.desktop_shortcut,
            self.start_menu_shortcut,
        ) {
            Ok(exe_path) => {
                if self.launch_after {
                    let _ = Command::new(&exe_path).spawn();
                }
                self.state = InstallState::Done(exe_path);
            }
            Err(err) => {
                self.state = InstallState::Error(err);
            }
        }
    }
}

impl eframe::App for SetupApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let accent = Color32::from_rgb(138, 92, 246);
        let muted = Color32::from_rgb(165, 162, 184);
        let surface = Color32::from_rgb(26, 24, 38);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(16, 15, 24))
                    .inner_margin(egui::Margin::same(24.0)),
            )
            .show(ctx, |ui| {
                // Header
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.logo {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(Vec2::splat(56.0))
                                .rounding(Rounding::same(12.0)),
                        );
                        ui.add_space(12.0);
                    }
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Synthism Setup")
                                .size(22.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new(format!("Version {APP_VERSION} · Windows x64"))
                                .size(12.5)
                                .color(accent),
                        );
                        ui.label(
                            RichText::new("Standalone installer — no Rust or dependencies required.")
                                .size(11.5)
                                .color(muted),
                        );
                        if self.updating {
                            let note = match &self.existing_version {
                                Some(version) => format!(
                                    "Updating Synthism {version} to {APP_VERSION}. Your library, settings and downloads are kept."
                                ),
                                None => format!(
                                    "Updating your existing Synthism installation to {APP_VERSION}. Your library, settings and downloads are kept."
                                ),
                            };
                            ui.label(
                                RichText::new(note)
                                    .size(11.5)
                                    .color(Color32::from_rgb(100, 220, 150)),
                            );
                        }
                    });
                });

                ui.add_space(18.0);

                match &self.state {
                    InstallState::Ready | InstallState::Error(_) => {
                        egui::Frame::none()
                            .fill(surface)
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::same(16.0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(if self.updating {
                                        "Update Existing Installation"
                                    } else {
                                        "Install Location"
                                    })
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::WHITE),
                                );
                                ui.add_space(6.0);
                                ui.horizontal(|ui| {
                                    let w = (ui.available_width() - 90.0).max(160.0);
                                    // Updating in place must reuse the folder of
                                    // the existing install so two copies never
                                    // end up side by side in Apps.
                                    ui.add_enabled(
                                        !self.updating,
                                        egui::TextEdit::singleline(&mut self.install_dir)
                                            .desired_width(w),
                                    );
                                    if ui
                                        .add_enabled(!self.updating, egui::Button::new("Browse..."))
                                        .clicked()
                                    {
                                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                            self.install_dir =
                                                folder.join("Synthism").display().to_string();
                                        }
                                    }
                                });

                                ui.add_space(14.0);
                                ui.checkbox(&mut self.desktop_shortcut, "Create Desktop shortcut");
                                ui.checkbox(
                                    &mut self.start_menu_shortcut,
                                    "Create Start Menu shortcut",
                                );
                                ui.checkbox(
                                    &mut self.launch_after,
                                    "Launch Synthism after installation",
                                );

                                if self.updating {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(
                                            "Synthism will close automatically if it is running. Your library, playlists, settings and downloads are preserved.",
                                        )
                                        .size(11.0)
                                        .color(muted),
                                    );
                                }
                            });

                        if let InstallState::Error(err) = &self.state {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!("Error: {err}"))
                                    .size(12.0)
                                    .color(Color32::from_rgb(240, 105, 105)),
                            );
                        }

                        ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                            ui.horizontal(|ui| {
                                if ui.button("Cancel").clicked() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                }
                                ui.add_space(8.0);
                                let action = if self.updating {
                                    "Update Synthism"
                                } else {
                                    "Install Synthism"
                                };
                                let install_btn = egui::Button::new(
                                    RichText::new(action)
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(accent)
                                .rounding(Rounding::same(8.0))
                                .min_size(Vec2::new(140.0, 34.0));
                                if ui.add(install_btn).clicked() {
                                    self.run_install();
                                }
                            });
                        });
                    }
                    InstallState::Done(exe_path) => {
                        egui::Frame::none()
                            .fill(surface)
                            .rounding(Rounding::same(10.0))
                            .inner_margin(egui::Margin::same(18.0))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(if self.updating {
                                        "Update Complete!"
                                    } else {
                                        "Installation Complete!"
                                    })
                                    .size(17.0)
                                    .strong()
                                    .color(Color32::from_rgb(100, 220, 150)),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{}:\n{}",
                                        if self.updating {
                                            format!("Synthism {APP_VERSION} has been updated in place at")
                                        } else {
                                            "Synthism has been installed to".to_string()
                                        },
                                        exe_path.parent().unwrap_or(exe_path).display()
                                    ))
                                    .size(12.5)
                                    .color(Color32::WHITE),
                                );
                            });

                        ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                            let finish_btn = egui::Button::new(
                                RichText::new("Finish").strong().color(Color32::WHITE),
                            )
                            .fill(accent)
                            .rounding(Rounding::same(8.0))
                            .min_size(Vec2::new(110.0, 34.0));
                            if ui.add(finish_btn).clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    }
                }
            });
    }
}

fn install_to(
    dir: &Path,
    desktop_shortcut: bool,
    start_menu_shortcut: bool,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("Cannot create folder: {e}"))?;
    let assets_dir = dir.join("assets");
    fs::create_dir_all(&assets_dir).map_err(|e| format!("Cannot create assets folder: {e}"))?;

    // Updating in place: the old app may still be running and would keep the
    // executable locked. Ask it to close, then force it if it is stuck.
    let exe_path = dir.join("synthism.exe");
    if exe_path.exists() {
        close_running_synthism()?;
    }

    fs::write(&exe_path, SYNTHISM_EXE)
        .map_err(|e| format!("Cannot write synthism.exe (is it currently running?): {e}"))?;

    let logo_path = assets_dir.join("logo.jpg");
    fs::write(&logo_path, LOGO_JPG).map_err(|e| format!("Cannot write logo.jpg: {e}"))?;

    let uninstall_bat = dir.join("uninstall.bat");
    let bat_content = format!(
        "@echo off\r\n\
         echo Uninstalling Synthism...\r\n\
         reg delete \"HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Synthism\" /f >nul 2>&1\r\n\
         del \"%USERPROFILE%\\Desktop\\Synthism.lnk\" >nul 2>&1\r\n\
         del \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Synthism.lnk\" >nul 2>&1\r\n\
         start \"\" /b cmd /c \"timeout /t 2 >nul & rmdir /s /q \\\"{dir}\\\"\"\r\n",
        dir = dir.display()
    );
    let _ = fs::write(&uninstall_bat, bat_content);

    // Register in Windows Installed Apps (HKCU, no admin required). Each value
    // is passed as an argument (not through `cmd`) so paths containing spaces,
    // `&`, `%` or non-ASCII characters are written exactly as-is.
    let uninstall_string = format!("\"{}\"", uninstall_bat.display());
    set_reg_string(UNINSTALL_KEY, "DisplayName", "Synthism");
    set_reg_string(UNINSTALL_KEY, "DisplayVersion", APP_VERSION);
    set_reg_string(UNINSTALL_KEY, "Publisher", "Synthism");
    set_reg_string(
        UNINSTALL_KEY,
        "InstallLocation",
        &dir.display().to_string(),
    );
    set_reg_string(UNINSTALL_KEY, "UninstallString", &uninstall_string);

    if desktop_shortcut {
        if let Some(desktop) = desktop_shortcut_path() {
            create_shortcut(&desktop, &exe_path, dir);
        }
    }

    if start_menu_shortcut {
        if let Some(start_menu) = start_menu_shortcut_path() {
            create_shortcut(&start_menu, &exe_path, dir);
        }
    }

    // Stamp Synthism's AppUserModelID onto the Start Menu shortcut (creating
    // it if needed) so the Windows media flyout shows "Synthism" instead of
    // "Unknown app". This is the same code path the app uses on launch.
    let _ = Command::new(&exe_path)
        .arg("--register-identity")
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    Ok(exe_path)
}

const UNINSTALL_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Synthism";

fn set_reg_string(key: &str, name: &str, data: &str) {
    let _ = Command::new("reg")
        .args(["add", key, "/v", name, "/t", "REG_SZ", "/d", data, "/f"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

fn desktop_shortcut_path() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .map(|path| path.join("Desktop").join("Synthism.lnk"))
}

fn start_menu_shortcut_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from).map(|path| {
        path.join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Synthism.lnk")
    })
}

fn default_install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Program Files"))
        .join("Programs")
        .join("Synthism")
}

/// Reads InstallLocation and DisplayVersion in one PowerShell call. Using
/// PowerShell (with UTF-8 output) instead of `reg query` keeps Unicode install
/// paths intact regardless of the console code page.
fn existing_install_registry() -> Option<(Option<PathBuf>, Option<String>)> {
    let script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
         $key = 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Synthism'; \
         $item = Get-ItemProperty -Path $key -ErrorAction SilentlyContinue; \
         if ($item) { Write-Output ('LOC=' + $item.InstallLocation); Write-Output ('VER=' + $item.DisplayVersion) }";
    let output = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut location = None;
    let mut version = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("LOC=") {
            let value = value.trim();
            if !value.is_empty() {
                location = Some(PathBuf::from(value));
            }
        } else if let Some(value) = line.strip_prefix("VER=") {
            let value = value.trim();
            if !value.is_empty() {
                version = Some(value.to_string());
            }
        }
    }

    if location.is_none() && version.is_none() {
        return None;
    }
    Some((location, version))
}

/// Finds an existing installation so the setup can update it in place instead
/// of installing a second copy. The registry entry written by the 0.3.0
/// installer is checked first; the default install path covers installs whose
/// registry entry was lost.
fn detect_existing_install() -> Option<(PathBuf, Option<String>)> {
    let registered = existing_install_registry();
    if let Some((Some(dir), version)) = &registered {
        if !dir.as_os_str().is_empty() && dir.join("synthism.exe").is_file() {
            return Some((dir.clone(), version.clone()));
        }
    }

    let default_dir = default_install_dir();
    if default_dir.join("synthism.exe").is_file() {
        return Some((
            default_dir,
            registered.and_then(|(_, version)| version),
        ));
    }
    None
}

fn process_running(image: &str) -> bool {
    Command::new("tasklist")
        .args([
            "/FI",
            &format!("IMAGENAME eq {image}"),
            "/FO",
            "CSV",
            "/NH",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .to_ascii_lowercase()
                .contains(&image.to_ascii_lowercase())
        })
        .unwrap_or(false)
}

/// Closes a running Synthism before replacing the executable. A normal
/// `taskkill` first (so the app can exit cleanly and flush its SQLite WAL),
/// then a forced kill if it does not respond.
fn close_running_synthism() -> Result<(), String> {
    if !process_running("synthism.exe") {
        return Ok(());
    }

    let _ = Command::new("taskkill")
        .args(["/IM", "synthism.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    for _ in 0..25 {
        if !process_running("synthism.exe") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }

    let _ = Command::new("taskkill")
        .args(["/IM", "synthism.exe", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    for _ in 0..15 {
        if !process_running("synthism.exe") {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }

    Err("Synthism is still running. Close it and try again.".into())
}

fn create_shortcut(lnk_path: &Path, target_exe: &Path, work_dir: &Path) {
    let ps = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $s = $ws.CreateShortcut('{}'); \
         $s.TargetPath = '{}'; \
         $s.WorkingDirectory = '{}'; \
         $s.Description = 'Synthism Music Player'; \
         $s.Save()",
        lnk_path.display().to_string().replace('\'', "''"),
        target_exe.display().to_string().replace('\'', "''"),
        work_dir.display().to_string().replace('\'', "''"),
    );
    let _ = Command::new("powershell")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}
