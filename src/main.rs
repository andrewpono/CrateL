#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod entries;
mod icons;
mod model;
mod platform;
mod ui;

/// App icon (window, taskbar, Alt+Tab; fallback for the tray).
/// The .exe's own icon is embedded by build.rs from `assets/icons/crate.ico`.
pub const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icons/crate.png");

fn main() -> eframe::Result {
    // A second instance just shows the first one's window and exits (as when
    // launched again from the Start menu or a shortcut).
    if platform::current::hand_off_to_running_instance() {
        return Ok(());
    }
    platform::current::init_com();

    let (mut app_config, mut notice) = config::read();
    let recovered = entries::recover_orphan_tabs(&mut app_config);
    if recovered > 0 {
        let text = match recovered {
            1 => "Recovered 1 tab missing from the settings".to_string(),
            n => format!("Recovered {n} tabs missing from the settings"),
        };
        notice = Some(match notice {
            Some(problem) => format!("{problem}. {text}"),
            None => text,
        });
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(app_config.ui.sane_size().unwrap_or([900.0, 600.0]))
        // The tab bar needs room for ☰, the (narrowed) search box, ⌄, "+" and
        // at least one tab; a narrower window couldn't show anything anyway.
        .with_min_inner_size([320.0, 200.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }
    let saved_pos = app_config.ui.sane_pos();
    if let Some(pos) = saved_pos {
        viewport = viewport.with_position(pos);
    }

    let options = eframe::NativeOptions {
        viewport,
        // No saved position (first run) — center of the screen.
        // `centered` would override a saved position, so only when there is none.
        centered: saved_pos.is_none(),
        // Renderer: default wgpu — a deliberate choice (2026-12). Measured (release,
        // Windows 11): window visible after ~300 ms, of which ~175 ms is window
        // and wgpu startup in eframe. The `glow` renderer (OpenGL) gave ~175 ms and
        // a 10 MB .exe instead of 17 MB, but needs the graphics card's OpenGL
        // driver — on virtual machines / Remote Desktop without a GPU Windows has
        // only OpenGL 1.1 and the app wouldn't start, while wgpu then falls back
        // to a software renderer (WARP). Forcing a single wgpu backend
        // (WGPU_BACKEND variable) didn't help: dx12 ~317 ms,
        // gl ~260 ms, and with vulkan the window never appeared.
        // The first run of each new .exe takes ~2 s (debug ~4 s) —
        // a one-time file scan by Windows, not the app.
        ..Default::default()
    };
    eframe::run_native(
        "CrateL",
        options,
        Box::new(|cc| {
            ui::apply_theme(&cc.egui_ctx, app_config.ui.theme);
            // The default font needn't be set — egui has it from the start.
            if app_config.ui.font != config::UiFont::Default {
                ui::apply_font(&cc.egui_ctx, app_config.ui.font);
            }
            platform::current::clipboard::init(cc);
            let tray = platform::current::tray::init(
                cc,
                &app_config.ui.hotkey,
                app_config.ui.minimize_to_tray,
            );
            Ok(Box::new(
                ui::App::new(app_config, &cc.egui_ctx)
                    .with_tray(tray)
                    .with_notice(notice),
            ))
        }),
    )
}
