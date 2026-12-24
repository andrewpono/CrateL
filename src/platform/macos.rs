//! macOS stub that keeps the cross-platform build compiling.
//! Planned: NSWorkspace icon(forFile:) through `objc2`/`cocoa`, and real
//! aliases/.webloc files in place of .lnk shortcuts.

use std::path::Path;

pub fn native_icon_rgba(_path: &str) -> Option<(u32, u32, Vec<u8>)> {
    None
}

pub fn create_shortcut(_target: &Path, _link_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "not implemented on this platform yet",
    ))
}

pub fn open_path(path: &Path) {
    let _ = std::process::Command::new("open").arg(path).spawn();
}

pub fn open_url(url: &str) {
    let _ = std::process::Command::new("open").arg(url).spawn();
}

/// Only used for .url shortcuts' icons, which are Windows-only.
pub fn default_browser() -> Option<std::path::PathBuf> {
    None
}

pub fn run_as_admin(path: &Path) {
    open_path(path);
}

pub fn show_properties(path: &Path) {
    let _ = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
}

pub fn show_in_folder(path: &Path) {
    let _ = std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn();
}

pub fn move_to_recycle_bin(_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "not implemented on this platform yet",
    ))
}

pub fn init_com() {}

pub fn uninit_com() {}

/// Single instance: no lock here yet (always "the first instance").
pub fn hand_off_to_running_instance() -> bool {
    false
}

pub fn native_icon_at_size(_path: &str, _px: u32) -> Option<(u32, u32, Vec<u8>)> {
    None
}

/// Segoe UI is a Windows font; it isn't available here.
pub fn segoe_ui_font() -> Option<Vec<u8>> {
    None
}

/// Shortcut target: .lnk shortcuts exist only on Windows.
pub fn shortcut_target(_link: &Path) -> Option<String> {
    None
}

pub fn shortcut_path(_link: &Path) -> Option<std::path::PathBuf> {
    None
}

/// The file clipboard isn't implemented here yet.
pub mod clipboard {
    use std::path::PathBuf;

    pub fn init(_cc: &eframe::CreationContext<'_>) {}

    pub fn take_paste_request() -> bool {
        false
    }

    pub fn copy_files(_paths: &[PathBuf], _cut: bool) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "not implemented on this platform yet",
        ))
    }

    pub fn has_files() -> bool {
        false
    }

    pub fn text() -> Option<String> {
        None
    }

    pub fn is_cut() -> bool {
        false
    }

    pub fn sequence() -> u32 {
        0
    }

    pub fn clear() {}

    pub fn files() -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn cursor_in_window() -> Option<[f32; 2]> {
        None
    }
}

/// The system tray isn't implemented here yet.
pub mod tray {
    pub fn init(
        _cc: &eframe::CreationContext<'_>,
        _hotkey: &str,
        _minimize_to_tray: bool,
    ) -> Result<Option<String>, String> {
        Err("not implemented on this platform yet".into())
    }

    pub fn set_hotkey(_text: &str) -> Result<(), String> {
        Err("not implemented on this platform yet".into())
    }

    pub fn set_minimize_to_tray(_enabled: bool) {}

    pub fn set_capturing(_on: bool) {}

    pub fn win_key_down() -> bool {
        false
    }
}
