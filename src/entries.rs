//! Entries inside a tab: a list read live from the tab's folder (real files
//! on disk — .lnk/.url shortcuts and others), plus small metadata (use
//! count) kept alongside in `.cratel-meta.json`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::config;
use crate::model::{SortMode, Tab};
use crate::platform;

const META_FILE: &str = ".cratel-meta.json";
/// Left behind only if writing `META_FILE` was cut short (see `config::write_atomic`).
const META_TMP: &str = ".cratel-meta.json.tmp";

/// A tab folder's own files, not entries.
fn is_meta_file(name: &std::ffi::OsStr) -> bool {
    name == META_FILE || name == META_TMP
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EntryMeta {
    #[serde(default)]
    uses: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TabMeta {
    #[serde(default)]
    entries: HashMap<String, EntryMeta>,
    /// Manual entry order (display names), used when
    /// `Tab::sort == SortMode::Manual`. Set by dragging in the UI.
    #[serde(default)]
    order: Vec<String>,
}

fn read_meta(dir: &Path) -> TabMeta {
    fs::read_to_string(dir.join(META_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Saves the tab's metadata. Where the file operation itself already
/// succeeded (rename, move, delete, a use count), a failure here is ignored:
/// only a use count or an order position is lost, and the file op isn't
/// undone over it. `set_order` reports it, since there the order is the point.
fn write_meta(dir: &Path, meta: &TabMeta) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(meta)?;
    config::write_atomic(&dir.join(META_FILE), text.as_bytes())
}

/// One entry in a tab — mirrors a real file on disk.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_shortcut: bool,
    pub uses: u32,
    pub modified: Option<SystemTime>,
    /// Creation time of the file in the tab folder, i.e. when the entry was
    /// added: a new shortcut or a copied file gets the current time (a copy
    /// keeps the original's modified time). Moving preserves it.
    pub added: Option<SystemTime>,
}

fn is_shortcut_ext(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("lnk") | Some("url")
    )
}

/// What the entry points to, for the tooltip: a .lnk's shortcut target (with
/// arguments), a .url file's address, or for a plain file/folder its path.
pub fn target_description(path: &Path) -> Option<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("lnk") => crate::platform::current::shortcut_target(path),
        Some("url") => url_of(&std::fs::read_to_string(path).ok()?),
        _ => Some(path.display().to_string()),
    }
}

/// What "Copy path" copies: a .lnk's shortcut target path (no arguments), a
/// .url file's address, or for a plain file/folder its path. The .lnk file
/// in CrateL's data folder is a storage detail — its path is returned only
/// when the shortcut doesn't point to a file (e.g. a Store app, a Control
/// Panel item), so the result is never empty.
pub fn path_to_copy(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let target = match ext.as_deref() {
        Some("lnk") => platform::current::shortcut_path(path).map(|t| t.display().to_string()),
        Some("url") => fs::read_to_string(path).ok().and_then(|c| url_of(&c)),
        _ => None,
    };
    target.unwrap_or_else(|| path.display().to_string())
}

/// Address from a .url file's contents (INI format: `URL=...` in `[InternetShortcut]`).
fn url_of(contents: &str) -> Option<String> {
    ini_value(contents, "url")
}

/// First non-empty `key=value` with that key (case-insensitive) in an INI text.
fn ini_value(contents: &str, wanted: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        (key.trim().eq_ignore_ascii_case(wanted) && !value.trim().is_empty())
            .then(|| value.trim().to_string())
    })
}

/// Whether the entry is a .url (Internet) shortcut.
pub fn is_url_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("url"))
}

/// The address a .url shortcut opens, if it has one with a scheme
/// ("https:", "mailto:", "steam:"…). Opening that directly, instead of the
/// file, keeps Windows' Internet Shortcut handler out of CrateL: that handler
/// touches the Favorites folder, which Controlled Folder Access blocks.
/// A value without a scheme (or a drive letter, "C:") gives `None`, so
/// the file is opened as before.
pub fn web_address(path: &Path) -> Option<String> {
    if !is_url_file(path) {
        return None;
    }
    let url = url_of(&fs::read_to_string(path).ok()?)?;
    let (scheme, _) = url.split_once(':')?;
    let valid = scheme.len() > 1
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then_some(url)
}

/// The icon file a .url shortcut names (`IconFile=`), when the shell can show
/// it without the Internet Shortcut handler: an existing .ico, or an .exe's
/// main icon (index 0). Anything else (a DLL resource, a web address) gives
/// `None`, and the default browser's icon is used instead.
pub fn url_icon_file(path: &Path) -> Option<PathBuf> {
    if !is_url_file(path) {
        return None;
    }
    let contents = fs::read_to_string(path).ok()?;
    let file = PathBuf::from(ini_value(&contents, "iconfile")?);
    let index = ini_value(&contents, "iconindex").unwrap_or_default();
    let kind = file.extension().map(|e| e.to_ascii_lowercase());
    let usable = match kind.as_ref().and_then(|e| e.to_str()) {
        Some("ico") => true,
        Some("exe") => matches!(index.as_str(), "" | "0"),
        _ => false,
    };
    (usable && file.is_absolute() && file.is_file()).then_some(file)
}

pub fn display_name(path: &Path) -> String {
    if is_shortcut_ext(path) {
        path.file_stem().map(|s| s.to_string_lossy().into_owned())
    } else {
        path.file_name().map(|s| s.to_string_lossy().into_owned())
    }
    .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Reads the tab folder's contents as a list of entries, sorted per the
/// tab's settings (mimics Explorer's "Sort by" menu).
pub fn list(tab: &Tab) -> Vec<Entry> {
    let Ok(dir) = config::ensure_tab_dir(&tab.id) else {
        return Vec::new();
    };
    let meta = read_meta(&dir);

    let mut entries: Vec<Entry> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| !is_meta_file(&e.file_name()))
        .map(|e| {
            let path = e.path();
            let name = display_name(&path);
            let uses = meta.entries.get(&name).map(|m| m.uses).unwrap_or(0);
            let fs_meta = e.metadata().ok();
            Entry {
                is_shortcut: is_shortcut_ext(&path),
                uses,
                modified: fs_meta.as_ref().and_then(|m| m.modified().ok()),
                added: fs_meta.as_ref().and_then(|m| m.created().ok()),
                name,
                path,
            }
        })
        .collect();

    match tab.sort {
        SortMode::Name => entries.sort_by_key(|e| e.name.to_lowercase()),
        SortMode::Added => entries.sort_by_key(|e| std::cmp::Reverse(e.added)),
        SortMode::Usage => entries.sort_by(|a, b| {
            b.uses
                .cmp(&a.uses)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }),
        SortMode::Manual => entries = apply_manual_order(entries, &meta.order),
    }
    entries
}

/// Arranges entries by the saved manual order (names); entries not in it
/// (new, never dragged) go to the end, sorted by name.
fn apply_manual_order(entries: Vec<Entry>, order: &[String]) -> Vec<Entry> {
    let mut by_name: HashMap<String, Entry> =
        entries.into_iter().map(|e| (e.name.clone(), e)).collect();
    let mut ordered: Vec<Entry> = order
        .iter()
        .filter_map(|name| by_name.remove(name))
        .collect();
    let mut rest: Vec<Entry> = by_name.into_values().collect();
    rest.sort_by_key(|e| e.name.to_lowercase());
    ordered.extend(rest);
    ordered
}

/// Order after moving entries `moved` (as a contiguous block, in their
/// `current_order` order) right before `target_name` — or to the end when
/// `None` or when the target itself is being moved.
pub fn moved_order(
    current_order: &[String],
    moved: &[String],
    target_name: Option<&str>,
) -> Vec<String> {
    let (block, mut order): (Vec<String>, Vec<String>) = current_order
        .iter()
        .cloned()
        .partition(|n| moved.contains(n));
    let target_idx = target_name
        .and_then(|t| order.iter().position(|n| n == t))
        .unwrap_or(order.len());
    order.splice(target_idx..target_idx, block);
    order
}

/// Moves entries `moved` right before `target_name` (or to the end when
/// `None`) in the manual order and saves it in the tab's metadata.
/// `current_order` is the entry names in the order currently shown in the UI
/// (what the user actually dragged), so the result matches the screen.
pub fn reorder(
    tab_id: &str,
    current_order: &[String],
    moved: &[String],
    target_name: Option<&str>,
) -> std::io::Result<()> {
    set_order(tab_id, moved_order(current_order, moved, target_name))
}

/// The tab's saved manual order (empty if never dragged) — saved before a
/// change so it can be undone.
pub fn manual_order(tab_id: &str) -> Vec<String> {
    config::tab_dir(tab_id)
        .map(|dir| read_meta(&dir).order)
        .unwrap_or_default()
}

pub fn set_order(tab_id: &str, order: Vec<String>) -> std::io::Result<()> {
    let dir = config::ensure_tab_dir(tab_id)?;
    let mut meta = read_meta(&dir);
    meta.order = order;
    write_meta(&dir, &meta)
}

/// Increments the entry's use count (for "Most used" sorting).
pub fn record_use(tab_id: &str, entry_name: &str) {
    let Some(dir) = config::tab_dir(tab_id) else {
        return;
    };
    let mut meta = read_meta(&dir);
    meta.entries.entry(entry_name.to_string()).or_default().uses += 1;
    let _ = write_meta(&dir, &meta);
}

fn unique_path(dir: &Path, wanted_name: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{wanted_name}.{ext}"));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{wanted_name} ({n}).{ext}"));
        n += 1;
    }
    candidate
}

/// Adds a dropped path to the tab: if it's already a shortcut (.lnk/.url),
/// copies it into the tab folder; otherwise creates a new shortcut to the
/// original file/folder — implementing the rule "anything dropped on a tab
/// becomes a shortcut, unless it already is one".
pub fn add_dropped(tab_id: &str, source: &Path) -> std::io::Result<PathBuf> {
    let dir = config::ensure_tab_dir(tab_id)?;
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| source.to_string_lossy().into_owned());

    if is_shortcut_ext(source) {
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("lnk")
            .to_string();
        let dest = unique_path(&dir, &stem, &ext);
        fs::copy(source, &dest)?;
        Ok(dest)
    } else {
        let dest = unique_path(&dir, &stem, "lnk");
        platform::current::create_shortcut(source, &dest)?;
        Ok(dest)
    }
}

/// Whether `path` is an entry of some tab (a file in its folder) — e.g. an
/// entry copied in CrateL and pasted back. Such an entry is copied, not
/// turned into a shortcut to a file in a tab folder.
pub fn is_tab_entry(path: &Path) -> bool {
    tab_of(path).is_some()
}

/// Id of the tab the file belongs to (`None` when it's outside all tabs).
pub fn tab_of(path: &Path) -> Option<String> {
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let dir = path.parent()?;
    let root = config::tabs_root()?;
    (lower(&root) == lower(dir.parent()?))
        .then(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
        .flatten()
}

/// Gives a tab back to every non-empty folder under `tabs` that no tab points
/// to (e.g. after the settings file was lost), so its shortcuts show up again
/// as "Recovered", "Recovered 2"… Returns how many tabs were added.
pub fn recover_orphan_tabs(config: &mut config::AppConfig) -> usize {
    config::tabs_root().map_or(0, |root| recover_orphans_in(config, &root))
}

fn recover_orphans_in(config: &mut config::AppConfig, root: &Path) -> usize {
    let mut orphans: Vec<String> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|id| config::is_valid_tab_id(id))
        .filter(|id| !config.tabs.iter().any(|t| t.id.eq_ignore_ascii_case(id)))
        .filter(|id| {
            fs::read_dir(root.join(id))
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .any(|e| !is_meta_file(&e.file_name()))
        })
        .collect();
    // Ids are creation times, so this keeps the tabs' original order.
    orphans.sort();
    for id in &orphans {
        let name = (1..)
            .map(|n| match n {
                1 => "Recovered".to_string(),
                n => format!("Recovered {n}"),
            })
            .find(|name| !config.tabs.iter().any(|t| &t.name == name))
            .unwrap_or_default();
        config.tabs.push(Tab::new(id.clone(), name));
    }
    orphans.len()
}

/// Adds an outside file (dropped or pasted) to the tab: another tab's entry
/// is copied, anything else goes through `add_dropped`.
pub fn add_external(tab_id: &str, source: &Path) -> std::io::Result<PathBuf> {
    if is_tab_entry(source) {
        copy_to_tab(source, tab_id)
    } else {
        add_dropped(tab_id, source)
    }
}

/// Web addresses in pasted text: every non-empty line must be one `http(s)://`
/// address with no spaces, otherwise the text isn't links (empty result).
pub fn urls_in_text(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let is_url = |line: &str| {
        let lower = line.to_ascii_lowercase();
        let rest = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"));
        rest.is_some_and(|r| !host_of(r).is_empty())
            && !line.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    if lines.is_empty() || !lines.iter().all(|l| is_url(l)) {
        return Vec::new();
    }
    lines.into_iter().map(str::to_string).collect()
}

/// Host part of an address without its scheme: no user info, port or "www.".
fn host_of(rest: &str) -> &str {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.rsplit_once(':') {
        // Not an IPv6 address's colon.
        Some((h, port)) if !port.contains(']') => h,
        _ => host,
    };
    host.strip_prefix("www.").unwrap_or(host)
}

/// Creates a .url shortcut for `url` in the tab, named after the site's host
/// ("example.com", then "example.com (2)"…).
pub fn add_url(tab_id: &str, url: &str) -> std::io::Result<PathBuf> {
    write_url(&config::ensure_tab_dir(tab_id)?, url)
}

fn write_url(dir: &Path, url: &str) -> std::io::Result<PathBuf> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let name: String = host_of(rest)
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    // The same rules as a tab folder's name: no device names, no trailing dot.
    let name = if config::is_valid_tab_id(&name) {
        &name
    } else {
        "Link"
    };
    let dest = unique_path(dir, name, "url");
    // .url files are ANSI INI files; non-ASCII characters are percent-encoded
    // as UTF-8, which browsers read back as the same address.
    let mut address = String::new();
    for c in url.chars() {
        if c.is_ascii() {
            address.push(c);
        } else {
            let mut buf = [0; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                address.push_str(&format!("%{b:02X}"));
            }
        }
    }
    let contents = format!("[InternetShortcut]\r\nURL={address}\r\n");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&dest)?;
    std::io::Write::write_all(&mut file, contents.as_bytes())?;
    Ok(dest)
}

/// Deletes an entry (moves it to the Recycle Bin, not permanently) and clears its metadata.
pub fn delete(tab_id: &str, entry: &Entry) -> std::io::Result<()> {
    delete_path(tab_id, &entry.path)
}

/// Like `delete`, but by path only (undoing a copy/add).
pub fn delete_path(tab_id: &str, path: &Path) -> std::io::Result<()> {
    platform::current::move_to_recycle_bin(path)?;
    if let Some(dir) = config::tab_dir(tab_id) {
        let mut meta = read_meta(&dir);
        meta.entries.remove(&display_name(path));
        let _ = write_meta(&dir, &meta);
    }
    Ok(())
}

/// Renames entry `name` (file `path`) to `new_name` and returns the new path.
/// Shortcuts keep their extension (.lnk/.url) — it isn't shown in the name;
/// for other files the entry name is the full file name, with extension.
/// Never overwrites another file (std::fs::rename on Windows would).
pub fn rename(tab_id: &str, name: &str, path: &Path, new_name: &str) -> std::io::Result<PathBuf> {
    let Some(dir) = config::tab_dir(tab_id) else {
        return Err(std::io::Error::other("no tab folder"));
    };
    let new_path = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if is_shortcut_ext(path) => dir.join(format!("{new_name}.{ext}")),
        _ => dir.join(new_name),
    };
    // A case-only change is the same file — allowed.
    let same_file =
        new_path.to_string_lossy().to_lowercase() == path.to_string_lossy().to_lowercase();
    if new_path.exists() && !same_file {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("\"{new_name}\" already exists"),
        ));
    }
    fs::rename(path, &new_path)?;

    let mut meta = read_meta(&dir);
    if let Some(m) = meta.entries.remove(name) {
        meta.entries.insert(new_name.to_string(), m);
    }
    // The entry keeps its place in the manual order.
    for n in meta.order.iter_mut().filter(|n| *n == name) {
        *n = new_name.to_string();
    }
    let _ = write_meta(&dir, &meta);
    Ok(new_path)
}

/// A free path in `dir` for a file named `file_name`: the same name, or
/// "name (2).ext", "name (3).ext"... if taken (as in Explorer).
fn unique_dest(dir: &Path, file_name: &Path) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = file_name
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match file_name.extension().and_then(|e| e.to_str()) {
        Some(ext) => unique_path(dir, &stem, ext),
        None => {
            let mut n = 2;
            loop {
                let c = dir.join(format!("{stem} ({n})"));
                if !c.exists() {
                    return c;
                }
                n += 1;
            }
        }
    }
}

/// Moves an entry (file) from tab folder `from_tab_id` to tab folder
/// `to_tab_id`. On a name clash appends " (2)" etc. The use count moves
/// with the entry; the entry is removed from the source's manual order.
/// Returns the new file path.
pub fn move_to_tab(
    from_tab_id: &str,
    entry_name: &str,
    entry_path: &Path,
    to_tab_id: &str,
) -> std::io::Result<PathBuf> {
    if from_tab_id == to_tab_id {
        return Ok(entry_path.to_path_buf());
    }
    let file_name = entry_path
        .file_name()
        .ok_or_else(|| std::io::Error::other("invalid entry path"))?;
    let dest_dir = config::ensure_tab_dir(to_tab_id)?;
    let dest = unique_dest(&dest_dir, Path::new(file_name));
    move_file(from_tab_id, entry_name, entry_path, &dest_dir, &dest)?;
    Ok(dest)
}

/// Undoes `move_to_tab`: the file returns exactly to `original` in tab
/// `to_tab_id`; if that path is taken, does nothing (error).
pub fn move_back(
    from_tab_id: &str,
    entry_name: &str,
    entry_path: &Path,
    to_tab_id: &str,
    original: &Path,
) -> std::io::Result<()> {
    if original.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("\"{}\" already exists", display_name(original)),
        ));
    }
    let dest_dir = config::ensure_tab_dir(to_tab_id)?;
    move_file(from_tab_id, entry_name, entry_path, &dest_dir, original)
}

/// Moves the file and its metadata (use count) to `dest` in `dest_dir`.
fn move_file(
    from_tab_id: &str,
    entry_name: &str,
    entry_path: &Path,
    dest_dir: &Path,
    dest: &Path,
) -> std::io::Result<()> {
    fs::rename(entry_path, dest)?;

    let mut uses = None;
    if let Some(src_dir) = config::tab_dir(from_tab_id) {
        let mut meta = read_meta(&src_dir);
        uses = meta.entries.remove(entry_name);
        meta.order.retain(|n| n != entry_name);
        let _ = write_meta(&src_dir, &meta);
    }
    if let Some(m) = uses.filter(|m| m.uses > 0) {
        let mut meta = read_meta(dest_dir);
        meta.entries.insert(display_name(dest), m);
        let _ = write_meta(dest_dir, &meta);
    }
    Ok(())
}

/// Copies an entry (file) to tab folder `to_tab_id` (Ctrl+drag). On a name
/// clash appends " (2)" etc. Returns the new path.
pub fn copy_to_tab(entry_path: &Path, to_tab_id: &str) -> std::io::Result<PathBuf> {
    let file_name = entry_path
        .file_name()
        .ok_or_else(|| std::io::Error::other("invalid entry path"))?;
    let dest_dir = config::ensure_tab_dir(to_tab_id)?;
    let dest = unique_dest(&dest_dir, Path::new(file_name));
    fs::copy(entry_path, &dest)?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_of_reads_internet_shortcut() {
        let file = "[{000214A0-0000-0000-C000-000000000046}]\r\nProp3=19,11\r\n[InternetShortcut]\r\nIDList=\r\nURL=https://example.com/a?b=c\r\n";
        assert_eq!(
            super::url_of(file).as_deref(),
            Some("https://example.com/a?b=c")
        );
        assert_eq!(
            super::url_of("[InternetShortcut]\nurl = http://x \n").as_deref(),
            Some("http://x")
        );
        assert_eq!(super::url_of("[InternetShortcut]\nIDList=\n"), None);
    }

    /// Pasted text counts as links only when every line is an http(s) address.
    #[test]
    fn urls_in_text_takes_only_address_lines() {
        use super::urls_in_text;
        assert_eq!(
            urls_in_text("  https://example.com/a?b=c \r\n"),
            ["https://example.com/a?b=c"]
        );
        assert_eq!(
            urls_in_text("HTTP://x.org\n\nhttps://y.org/p\n"),
            ["HTTP://x.org", "https://y.org/p"]
        );
        for not_links in [
            "",
            "  \n",
            "example.com",
            "ftp://example.com",
            "https://",
            "https:///path",
            "see https://example.com",
            "https://example.com/a b",
            "https://example.com\nplain words",
        ] {
            assert!(urls_in_text(not_links).is_empty(), "{not_links:?}");
        }
    }

    /// Opening a .url uses its address only when it has a real scheme, and
    /// its icon file only when the shell can show it without the handler.
    #[test]
    fn web_address_and_icon_file_from_url_shortcuts() {
        let dir = std::env::temp_dir().join(format!("cratel_url_open_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let url_file = |name: &str, body: &str| {
            let path = dir.join(name);
            fs::write(&path, format!("[InternetShortcut]\r\n{body}")).unwrap();
            path
        };

        let site = url_file("Site.url", "URL=https://example.com/\r\n");
        assert_eq!(web_address(&site).as_deref(), Some("https://example.com/"));
        let mail = url_file("Mail.url", "URL=mailto:a@b.c\r\n");
        assert_eq!(web_address(&mail).as_deref(), Some("mailto:a@b.c"));
        for (name, body) in [
            ("Drive.url", "URL=C:\\Windows\\notepad.exe\r\n"),
            ("Bare.url", "URL=notepad.exe\r\n"),
            ("Empty.url", "IDList=\r\n"),
        ] {
            assert_eq!(web_address(&url_file(name, body)), None, "{name}");
        }
        let not_url = dir.join("notes.txt");
        fs::write(&not_url, "URL=https://example.com/").unwrap();
        assert_eq!(web_address(&not_url), None);

        let ico = dir.join("site.ico");
        fs::write(&ico, b"").unwrap();
        let exe = dir.join("app.exe");
        fs::write(&exe, b"").unwrap();
        let with_icon = |name: &str, file: &Path, index: &str| {
            url_file(
                name,
                &format!("URL=https://x/\r\nIconFile={}\r\n{index}", file.display()),
            )
        };
        let ico_link = with_icon("Ico.url", &ico, "IconIndex=0\r\n");
        assert_eq!(url_icon_file(&ico_link), Some(ico.clone()));
        let exe_link = with_icon("Exe.url", &exe, "");
        assert_eq!(url_icon_file(&exe_link), Some(exe.clone()));
        let exe_other = with_icon("ExeOther.url", &exe, "IconIndex=3\r\n");
        assert_eq!(url_icon_file(&exe_other), None);
        let missing = with_icon("Missing.url", &dir.join("gone.ico"), "");
        assert_eq!(url_icon_file(&missing), None);
        assert_eq!(url_icon_file(&site), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn host_of_strips_user_port_and_www() {
        use super::host_of;
        assert_eq!(host_of("www.example.com/a"), "example.com");
        assert_eq!(host_of("user:pw@example.com:8080/x"), "example.com");
        assert_eq!(host_of("[::1]:3000/"), "[::1]");
        assert_eq!(host_of("[::1]"), "[::1]");
        assert_eq!(host_of("example.com?q#f"), "example.com");
    }

    /// A pasted address becomes "<host>.url", numbered on repeats, with
    /// non-ASCII characters percent-encoded so the file reads back the same.
    #[test]
    fn write_url_names_by_host_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("cratel_url_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let first = write_url(&dir, "https://www.example.com/a?b=c").unwrap();
        assert_eq!(first, dir.join("example.com.url"));
        assert_eq!(path_to_copy(&first), "https://www.example.com/a?b=c");
        let second = write_url(&dir, "https://example.com/other").unwrap();
        assert_eq!(second, dir.join("example.com (2).url"));

        let wiki = write_url(&dir, "https://de.wikipedia.org/wiki/Straße").unwrap();
        assert_eq!(
            path_to_copy(&wiki),
            "https://de.wikipedia.org/wiki/Stra%C3%9Fe"
        );
        // A host that can't be a file name.
        let odd = write_url(&dir, "http://con/").unwrap();
        assert_eq!(odd, dir.join("Link.url"));

        let _ = fs::remove_dir_all(&dir);
    }

    /// Folders under `tabs` that no tab points to get a "Recovered" tab back,
    /// in id order; empty folders (or ones with only metadata) don't.
    #[test]
    fn recover_orphans_adds_tabs_for_unknown_non_empty_folders() {
        use crate::model::Tab;
        let root = std::env::temp_dir().join(format!("cratel_orphans_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (id, file) in [
            ("100", Some("known.lnk")),
            ("300", Some("b.url")),
            ("200", Some("a.lnk")),
            ("400", Some(super::META_FILE)),
            ("500", None),
        ] {
            let dir = root.join(id);
            std::fs::create_dir_all(&dir).unwrap();
            if let Some(file) = file {
                std::fs::write(dir.join(file), "").unwrap();
            }
        }
        let mut config = crate::config::AppConfig::default();
        config.tabs.push(Tab::new("100", "Main"));
        config.tabs.push(Tab::new("999", "Recovered"));

        assert_eq!(super::recover_orphans_in(&mut config, &root), 2);
        let tabs: Vec<(&str, &str)> = config
            .tabs
            .iter()
            .map(|t| (t.id.as_str(), t.name.as_str()))
            .collect();
        assert_eq!(
            tabs,
            [
                ("100", "Main"),
                ("999", "Recovered"),
                ("200", "Recovered 2"),
                ("300", "Recovered 3")
            ]
        );
        // A second run finds nothing new.
        assert_eq!(super::recover_orphans_in(&mut config, &root), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// "Copy path": the shortcut target instead of the .lnk file, the address
    /// from a .url, and for a plain file or a .url without an address — its own path.
    #[test]
    fn path_to_copy_gives_target_url_or_own_path() {
        let dir = std::env::temp_dir().join(format!("cratel_copy_path_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let plain = dir.join("notes.txt");
        fs::write(&plain, b"hi").unwrap();
        assert_eq!(path_to_copy(&plain), plain.display().to_string());

        let url = dir.join("Site.url");
        fs::write(&url, "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
        assert_eq!(path_to_copy(&url), "https://example.com/");

        let empty_url = dir.join("Empty.url");
        fs::write(&empty_url, "[InternetShortcut]\r\nIDList=\r\n").unwrap();
        assert_eq!(path_to_copy(&empty_url), empty_url.display().to_string());

        #[cfg(windows)]
        {
            crate::platform::current::init_com();
            let link = dir.join("Notes.lnk");
            crate::platform::current::create_shortcut(&plain, &link).unwrap();
            // Compared resolved: %TEMP% may be a short 8.3 path (CI runners), and
            // Windows hands back the long one from the shortcut.
            assert_eq!(
                fs::canonicalize(path_to_copy(&link)).unwrap(),
                fs::canonicalize(&plain).unwrap()
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    use super::*;

    /// Full cycle of a folder-backed tab: drop a file (converted to a
    /// shortcut) -> list -> rename -> delete (to the Recycle Bin) -> gone
    /// from the list. The only way to check for real, not just "in theory",
    /// that the whole path works on a real file system and real Windows COM.
    #[test]
    fn drop_rename_delete_round_trip() {
        crate::platform::current::init_com();

        let tab_id = "test-tab-entries-roundtrip";
        if let Some(dir) = config::tab_dir(tab_id) {
            let _ = fs::remove_dir_all(&dir);
        }

        let source_dir =
            std::env::temp_dir().join(format!("cratel_test_source_{}", std::process::id()));
        fs::create_dir_all(&source_dir).unwrap();
        let source = source_dir.join("source.txt");
        fs::write(&source, b"hi").unwrap();

        let tab = Tab::new(tab_id, "Test");

        let created = add_dropped(tab_id, &source).expect("add_dropped should succeed");
        assert!(created.exists());
        assert_eq!(created.extension().and_then(|e| e.to_str()), Some("lnk"));

        let listed = list(&tab);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "source");
        assert!(listed[0].is_shortcut);

        rename(tab_id, &listed[0].name, &listed[0].path, "renamed").expect("rename should succeed");
        let listed2 = list(&tab);
        assert_eq!(listed2.len(), 1);
        assert_eq!(listed2[0].name, "renamed");

        delete(tab_id, &listed2[0]).expect("delete should succeed");
        let listed3 = list(&tab);
        assert!(listed3.is_empty());

        if let Some(dir) = config::tab_dir(tab_id) {
            let _ = fs::remove_dir_all(&dir);
        }
        let _ = fs::remove_dir_all(&source_dir);
    }

    /// Dragging: three real files in a tab; dragging the first onto the third
    /// should give the order b, a, c (inserted right before the target),
    /// persisted across `list` calls.
    #[test]
    fn reorder_persists_manual_order() {
        crate::platform::current::init_com();

        let tab_id = "test-tab-entries-reorder";
        if let Some(dir) = config::tab_dir(tab_id) {
            let _ = fs::remove_dir_all(&dir);
        }

        let dir = config::ensure_tab_dir(tab_id).unwrap();
        fs::write(dir.join("a.txt"), b"a").unwrap();
        fs::write(dir.join("b.txt"), b"b").unwrap();
        fs::write(dir.join("c.txt"), b"c").unwrap();

        let mut tab = Tab::new(tab_id, "Test");
        let initial = list(&tab);
        let names: Vec<String> = initial.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec!["a.txt", "b.txt", "c.txt"]);

        reorder(tab_id, &names, &["a.txt".into()], Some("c.txt")).expect("reorder should succeed");
        tab.sort = SortMode::Manual;
        let reordered = list(&tab);
        let reordered_names: Vec<String> = reordered.iter().map(|e| e.name.clone()).collect();
        assert_eq!(reordered_names, vec!["b.txt", "a.txt", "c.txt"]);

        // A drop on the empty space after the last entry = to the end.
        reorder(tab_id, &reordered_names, &["b.txt".into()], None).expect("reorder should succeed");
        let names: Vec<String> = list(&tab).iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec!["a.txt", "c.txt", "b.txt"]);

        if let Some(dir) = config::tab_dir(tab_id) {
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// Several selected entries move as a contiguous block, in their own
    /// order, whether or not they were adjacent.
    #[test]
    fn moved_order_moves_selection_as_block() {
        let order: Vec<String> = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        let moved: Vec<String> = ["d", "a"].map(String::from).to_vec();
        assert_eq!(
            moved_order(&order, &moved, Some("c")),
            ["b", "a", "d", "c", "e"]
        );
        assert_eq!(moved_order(&order, &moved, None), ["b", "c", "e", "a", "d"]);
        // The target is among the moved — nothing to insert before: to the end.
        assert_eq!(
            moved_order(&order, &moved, Some("a")),
            ["b", "c", "e", "a", "d"]
        );
    }

    /// Moving an entry to another tab: the file leaves the source, appears in
    /// the destination, the use count moves with it, and a name clash gives " (2)".
    #[test]
    fn move_to_tab_moves_file_meta_and_resolves_name_clash() {
        let from = "test-tab-entries-move-from";
        let to = "test-tab-entries-move-to";
        for id in [from, to] {
            if let Some(dir) = config::tab_dir(id) {
                let _ = fs::remove_dir_all(&dir);
            }
        }
        let from_dir = config::ensure_tab_dir(from).unwrap();
        let to_dir = config::ensure_tab_dir(to).unwrap();
        fs::write(from_dir.join("app.lnk"), b"x").unwrap();
        fs::write(from_dir.join("other.lnk"), b"y").unwrap();
        fs::write(to_dir.join("other.lnk"), b"z").unwrap();
        record_use(from, "app");
        record_use(from, "app");

        let from_tab = Tab::new(from, "From");
        let to_tab = Tab::new(to, "To");
        let src = list(&from_tab);
        let app = src.iter().find(|e| e.name == "app").unwrap();
        let other = src.iter().find(|e| e.name == "other").unwrap();

        let moved = move_to_tab(from, &app.name, &app.path, to).unwrap();
        assert_eq!(moved, to_dir.join("app.lnk"));
        let clashed = move_to_tab(from, &other.name, &other.path, to).unwrap();
        assert_eq!(clashed, to_dir.join("other (2).lnk"));

        assert!(list(&from_tab).is_empty());
        let dest = list(&to_tab);
        let mut names: Vec<&str> = dest.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["app", "other", "other (2)"]);
        assert_eq!(dest.iter().find(|e| e.name == "app").unwrap().uses, 2);

        // Copy (Ctrl+drag): the original stays, the copy gets " (2)".
        fs::write(from_dir.join("app.lnk"), b"x").unwrap();
        let copied = copy_to_tab(&from_dir.join("app.lnk"), to).unwrap();
        assert_eq!(copied, to_dir.join("app (2).lnk"));
        assert!(from_dir.join("app.lnk").exists());
        assert_eq!(fs::read(&copied).unwrap(), b"x");

        // Pasting another tab's entry copies the file, not a shortcut to it.
        assert!(is_tab_entry(&from_dir.join("app.lnk")));
        assert!(!is_tab_entry(&std::env::temp_dir().join("app.lnk")));
        assert_eq!(tab_of(&from_dir.join("app.lnk")).as_deref(), Some(from));
        let pasted = add_external(to, &from_dir.join("app.lnk")).unwrap();
        assert_eq!(pasted, to_dir.join("app (3).lnk"));
        assert_eq!(fs::read(&pasted).unwrap(), b"x");
        fs::remove_file(&pasted).unwrap();

        // Undoing a move: returns under exactly the same name, with its use
        // count; a taken path is not overwritten.
        fs::remove_file(from_dir.join("app.lnk")).unwrap();
        move_back(to, "app", &moved, from, &from_dir.join("app.lnk")).unwrap();
        assert!(from_dir.join("app.lnk").exists() && !moved.exists());
        let back = list(&from_tab);
        assert_eq!(back.iter().find(|e| e.name == "app").unwrap().uses, 2);
        assert!(move_back(to, "other (2)", &clashed, to, &to_dir.join("other.lnk")).is_err());
        assert_eq!(fs::read(to_dir.join("other.lnk")).unwrap(), b"z");

        for id in [from, to] {
            if let Some(dir) = config::tab_dir(id) {
                let _ = fs::remove_dir_all(&dir);
            }
        }
    }

    /// Rename: a plain file keeps the typed extension (no second one added),
    /// its place in the manual order stays, and another existing entry's name
    /// doesn't overwrite it.
    #[test]
    fn rename_keeps_order_and_never_overwrites() {
        let tab_id = "test-tab-entries-rename";
        if let Some(dir) = config::tab_dir(tab_id) {
            let _ = fs::remove_dir_all(&dir);
        }
        let dir = config::ensure_tab_dir(tab_id).unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            fs::write(dir.join(n), n).unwrap();
        }
        let names: Vec<String> = ["a.txt", "b.txt", "c.txt"].map(String::from).to_vec();
        reorder(tab_id, &names, &["a.txt".into()], None).unwrap();

        let new_path = rename(tab_id, "a.txt", &dir.join("a.txt"), "z.txt").unwrap();
        assert_eq!(new_path, dir.join("z.txt"));
        assert_eq!(manual_order(tab_id), ["b.txt", "c.txt", "z.txt"]);

        assert!(rename(tab_id, "b.txt", &dir.join("b.txt"), "c.txt").is_err());
        assert_eq!(fs::read(dir.join("c.txt")).unwrap(), b"c.txt");
        assert!(dir.join("b.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
