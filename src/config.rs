//! Reading/writing the app configuration (tabs, entries, UI state) as JSON.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::model::Tab;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default = "default_true")]
    pub sidebar: bool,
    #[serde(default)]
    pub theme: Theme,
    #[serde(default)]
    pub font: UiFont,
    #[serde(default)]
    pub icon_mode: IconMode,
    /// The minimize button hides the window to the tray instead of the taskbar.
    #[serde(default)]
    pub minimize_to_tray: bool,
    /// Global hotkey that shows/hides the window, e.g. "Win+Alt+Space";
    /// empty — no hotkey.
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    /// Window size (width, height) in egui points, from the last close.
    #[serde(default)]
    pub size: Option<[f32; 2]>,
    /// Position of the window's top-left corner (including the frame), from the last close.
    #[serde(default)]
    pub pos: Option<[f32; 2]>,
    /// Id of the tab open at the last close — opened at startup.
    #[serde(default)]
    pub last_tab: Option<String>,
    /// On-disk icon cache (`icon_cache_dir`): icons appear right away at
    /// startup instead of being extracted from the shell one by one.
    #[serde(default = "default_true")]
    pub icon_cache: bool,
}

/// App color theme; `System` follows the system setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// UI typeface. `SegoeUi` exists only on Windows — loaded from the system
/// fonts folder; if the file is missing, egui's default font stays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiFont {
    #[default]
    Default,
    SegoeUi,
}

/// How the icon image is made at the size it's drawn at (menu ☰ →
/// "Icons"). An icon is never enlarged beyond its largest variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IconMode {
    /// The shell gives the icon at exactly that size — with the hand-drawn
    /// variant for small sizes, crisp as in Explorer.
    #[default]
    Sharp,
    /// The large variant (up to 256x256) shrunk by us with averaging — softer,
    /// as in DeskL.
    Smooth,
}

fn default_true() -> bool {
    true
}

fn default_hotkey() -> String {
    "Win+Alt+Space".to_owned()
}

/// The same defaults as when loading a file without the given field.
impl Default for UiState {
    fn default() -> Self {
        UiState {
            sidebar: default_true(),
            theme: Theme::default(),
            font: UiFont::default(),
            icon_mode: IconMode::default(),
            minimize_to_tray: false,
            hotkey: default_hotkey(),
            size: None,
            pos: None,
            last_tab: None,
            icon_cache: default_true(),
        }
    }
}

/// Sane absolute limits for the window size/position read from the config
/// file, before anything is known about this computer's actual monitors.
/// They only guard against nonsense values (e.g. a hand-corrupted file) —
/// the actual fit to the current screen (when the config comes from another
/// computer/resolution) is done by `ui::App` once the window exists and the
/// real monitor size is known.
const MIN_WINDOW_SIZE: f32 = 300.0;
const MAX_WINDOW_SIZE: f32 = 8000.0;
const MAX_ABS_POSITION: f32 = 20_000.0;

impl UiState {
    /// Returns the saved window size, if it's within sane limits.
    pub fn sane_size(&self) -> Option<[f32; 2]> {
        let [w, h] = self.size?;
        (w.is_finite()
            && h.is_finite()
            && (MIN_WINDOW_SIZE..=MAX_WINDOW_SIZE).contains(&w)
            && (MIN_WINDOW_SIZE..=MAX_WINDOW_SIZE).contains(&h))
        .then_some([w, h])
    }

    /// Returns the saved window position, if it's within sane limits.
    pub fn sane_pos(&self) -> Option<[f32; 2]> {
        let [x, y] = self.pos?;
        (x.is_finite()
            && y.is_finite()
            && x.abs() <= MAX_ABS_POSITION
            && y.abs() <= MAX_ABS_POSITION)
            .then_some([x, y])
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub ui: UiState,
}

/// App data folder: `%APPDATA%\CrateL` on Windows,
/// `~/Library/Application Support/CrateL` on macOS, `~/.config/CrateL` on Linux.
pub fn data_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join("CrateL"))
}

/// Icon cache (`icons.rs`): `%LOCALAPPDATA%\CrateL\icons` on Windows,
/// `~/Library/Caches/CrateL/icons` on macOS, `~/.cache/CrateL/icons` on
/// Linux. Local, not "roaming" — it's only a rebuildable copy.
pub fn icon_cache_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.cache_dir().join("CrateL").join("icons"))
}

pub fn config_path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("cratel_config.json"))
}

/// Parent folder of the tab folders, e.g. `%APPDATA%\CrateL\tabs`.
pub fn tabs_root() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("tabs"))
}

/// The tab's actual folder — it is the tab's "content": its files
/// (.lnk/.url shortcuts and others) are the entry list. `None` for an id
/// that isn't a plain folder name (see `is_valid_tab_id`), so a bad id can
/// never point outside `tabs`.
pub fn tab_dir(tab_id: &str) -> Option<PathBuf> {
    if !is_valid_tab_id(tab_id) {
        return None;
    }
    tabs_root().map(|root| root.join(tab_id))
}

/// Like `tab_dir`, but also creates the folder if it doesn't exist yet.
pub fn ensure_tab_dir(tab_id: &str) -> std::io::Result<PathBuf> {
    if !is_valid_tab_id(tab_id) {
        return Err(io::Error::other("invalid tab id"));
    }
    let dir = tab_dir(tab_id).ok_or_else(|| std::io::Error::other("no app data folder"))?;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// A tab id names the tab's folder under `tabs`, so it must be one plain
/// folder name: not empty, not "." or "..", no path separators, drive or
/// stream colons, or other characters Windows forbids in names, no trailing
/// dot or space, and not a device name such as CON or COM1. Generated ids
/// (creation time in ms, maybe with "-2") always pass; a hand-edited config
/// might not.
pub fn is_valid_tab_id(id: &str) -> bool {
    if id.is_empty()
        || id.len() > 100
        || id.ends_with(['.', ' '])
        || id
            .chars()
            .any(|c| c.is_control() || r#"<>:"/\|?*"#.contains(c))
    {
        return false;
    }
    let stem = id.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered_device = stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit();
    !(["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str()) || numbered_device)
}

/// Removes tabs whose id isn't a valid folder name, and all but the first of
/// tabs sharing an id (letter case ignored, as on Windows). Such tabs would
/// point outside `tabs` or at another tab's folder, where deleting the tab
/// would delete someone else's files. Returns how many were removed.
fn drop_unsafe_tabs(config: &mut AppConfig) -> usize {
    let before = config.tabs.len();
    let mut seen = std::collections::HashSet::new();
    config
        .tabs
        .retain(|t| is_valid_tab_id(&t.id) && seen.insert(t.id.to_lowercase()));
    before - config.tabs.len()
}

/// Set when the config file exists but couldn't be read: `write` then
/// leaves it alone for the rest of the session instead of replacing it.
static KEEP_CONFIG_FILE: AtomicBool = AtomicBool::new(false);

/// The config, plus a message for the user when the file couldn't be used.
/// A missing file (first run) gives the defaults and no message. An invalid
/// file is moved aside as `cratel_config.bad-<ms>.json` and the app starts
/// with defaults. A file that can't be read (locked, no access) is never
/// overwritten in this session.
pub fn read() -> (AppConfig, Option<String>) {
    let Some(path) = config_path() else {
        return (AppConfig::default(), None);
    };
    let loaded = load(&path);
    if loaded.keep_file {
        KEEP_CONFIG_FILE.store(true, Ordering::Relaxed);
    }
    (loaded.config, loaded.notice)
}

struct Loaded {
    config: AppConfig,
    notice: Option<String>,
    /// Don't write over the file in this session.
    keep_file: bool,
}

fn load(path: &Path) -> Loaded {
    let defaults = |notice: String, keep_file: bool| Loaded {
        config: AppConfig::default(),
        notice: Some(notice),
        keep_file,
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                config: AppConfig::default(),
                notice: None,
                keep_file: false,
            };
        }
        Err(err) => {
            return defaults(
                format!("Couldn't read the settings; changes won't be saved until restart ({err})"),
                true,
            );
        }
    };
    let parse_err = match serde_json::from_str::<AppConfig>(&text) {
        Ok(mut config) => {
            let dropped = drop_unsafe_tabs(&mut config);
            if dropped == 0 {
                return Loaded {
                    config,
                    notice: None,
                    keep_file: false,
                };
            }
            // The next save leaves those tabs out, so the file as it was is
            // kept as a copy first.
            let tabs = if dropped == 1 { "tab" } else { "tabs" };
            let backup = backup_path(path);
            let (notice, keep_file) = match fs::copy(path, &backup) {
                Ok(_) => (
                    format!(
                        "Ignored {dropped} {tabs} with an invalid or duplicate id; the file as it was is kept as {}",
                        file_name(&backup)
                    ),
                    false,
                ),
                Err(_) => (
                    format!("Ignored {dropped} {tabs} with an invalid or duplicate id; changes won't be saved until restart"),
                    true,
                ),
            };
            return Loaded {
                config,
                notice: Some(notice),
                keep_file,
            };
        }
        Err(err) => err,
    };
    let backup = backup_path(path);
    match fs::rename(path, &backup) {
        Ok(()) => defaults(
            format!(
                "Settings file was invalid; kept as {} ({parse_err})",
                file_name(&backup)
            ),
            false,
        ),
        Err(_) => defaults(
            format!("Settings file is invalid; changes won't be saved until restart ({parse_err})"),
            true,
        ),
    }
}

/// Where a config file that can't be used as is gets kept:
/// `cratel_config.bad-<ms>.json` next to it.
fn backup_path(path: &Path) -> PathBuf {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    path.with_file_name(format!("cratel_config.bad-{ms}.json"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// True when the settings file couldn't be read at startup: `write` then
/// refuses, on purpose, for the whole session.
pub fn saving_disabled() -> bool {
    KEEP_CONFIG_FILE.load(Ordering::Relaxed)
}

pub fn write(config: &AppConfig) -> io::Result<()> {
    if saving_disabled() {
        return Err(io::Error::other(
            "the settings file couldn't be read at startup",
        ));
    }
    let Some(path) = config_path() else {
        return Err(io::Error::other("no app data folder"));
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config)?;
    write_atomic(&path, text.as_bytes())
}

/// Path of the temporary file `write_atomic` writes first: the name plus ".tmp".
pub fn temp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Writes the whole file or nothing: the data goes to a temporary file next
/// to it, which then replaces the file in one step. A crash or power cut
/// mid-write leaves the old file intact instead of a truncated one.
///
/// Replacing fails while another program (an antivirus scanner, a backup or
/// sync tool) holds the file open without allowing deletion; such locks are
/// usually brief, so it's retried a few times. If it still fails, the old
/// file stays as it was and the error is returned — never a write in place,
/// which a crash could leave half done.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_path(path);
    let written = fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let mut retries = 0;
    loop {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(_) if retries < 3 => {
                retries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20 * retries));
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                return Err(err);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cratel_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Fields older versions wrote (a tab's "web") are ignored, not an error.
    #[test]
    fn old_fields_still_load() {
        let text = r#"{"tabs":[{"id":"1","name":"A","web":false}],"ui":{}}"#;
        let config: AppConfig = serde_json::from_str(text).unwrap();
        assert_eq!(config.tabs[0].name, "A");
    }

    #[test]
    fn load_handles_missing_valid_and_invalid_files() {
        let dir = temp_dir("config_load");
        let path = dir.join("cratel_config.json");

        let missing = load(&path);
        assert!(missing.notice.is_none() && !missing.keep_file);
        assert!(missing.config.tabs.is_empty());

        fs::write(&path, r#"{"tabs":[{"id":"1","name":"Work"}]}"#).unwrap();
        let valid = load(&path);
        assert!(valid.notice.is_none() && !valid.keep_file);
        assert_eq!(valid.config.tabs[0].name, "Work");

        // Truncated JSON: moved aside, defaults, a message, writes allowed.
        let broken = r#"{"tabs":[{"id":"1","na"#;
        fs::write(&path, broken).unwrap();
        let invalid = load(&path);
        assert!(invalid.notice.is_some() && !invalid.keep_file);
        assert!(invalid.config.tabs.is_empty());
        assert!(!path.exists(), "the invalid file should be moved aside");
        let backups: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains("cratel_config.bad-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), broken);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_ids_must_be_plain_folder_names() {
        for good in ["1797384473714", "1797384473714-2", "Work", "my tab", "a.b"] {
            assert!(is_valid_tab_id(good), "{good:?} should be valid");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            r"a\b",
            r"..\x",
            "C:",
            r"C:\Windows",
            "a:stream",
            "x.",
            "x ",
            "CON",
            "nul",
            "Com1",
            "LPT9.txt",
            "a*b",
            "a\nb",
        ] {
            assert!(!is_valid_tab_id(bad), "{bad:?} should be invalid");
            assert!(tab_dir(bad).is_none(), "{bad:?} must not give a folder");
        }
    }

    #[test]
    fn load_drops_unsafe_tabs_and_keeps_a_copy() {
        let dir = temp_dir("config_unsafe_tabs");
        let path = dir.join("cratel_config.json");
        let text = r#"{"tabs":[
            {"id":"1","name":"A"},
            {"id":"..","name":"Up"},
            {"id":"C:\\Windows","name":"Abs"},
            {"id":"","name":"Empty"},
            {"id":"2","name":"B"},
            {"id":"1","name":"Same folder as A"}
        ]}"#;
        fs::write(&path, text).unwrap();
        let loaded = load(&path);
        let names: Vec<&str> = loaded.config.tabs.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["A", "B"]);
        assert!(!loaded.keep_file);
        assert!(loaded.notice.unwrap().contains("Ignored 4 tabs"));
        // The original stays in place, plus a copy as it was.
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let copies = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("cratel_config.bad-")
            })
            .count();
        assert_eq!(copies, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A file held open without delete sharing (as a scanner or sync tool
    /// might) can't be replaced: the write fails and the old file stays
    /// whole, with no temp file left behind.
    #[cfg(windows)]
    #[test]
    fn write_atomic_keeps_a_locked_file_intact() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        let dir = temp_dir("write_atomic_locked");
        let path = dir.join("data.json");
        fs::write(&path, "old").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        drop(lock);
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        assert!(!temp_path(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp() {
        let dir = temp_dir("write_atomic");
        let path = dir.join("data.json");
        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        assert!(!temp_path(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
