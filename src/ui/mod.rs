//! Main application window: tab bar + a grid of entries loaded live
//! from the tab's folder (see `crate::entries`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use egui::{pos2, vec2, ViewportCommand};

use crate::config::{self, AppConfig, IconMode, Theme, UiFont};
use crate::entries::{self, Entry};
use crate::icons::{IconLoader, IconRequest};
use crate::model::{SortMode, Tab, ViewMode};
use crate::platform;

/// Key name in the shortcut notation understood by `tray::set_hotkey`
/// (global-hotkey): punctuation as symbols, the rest as in egui
/// ("K", "7", "F5", "Space", "Up"...). A key the parser doesn't know is
/// rejected by `set_hotkey`, which shows a message.
fn hotkey_key_name(key: egui::Key) -> &'static str {
    use egui::Key;
    match key {
        Key::Backtick => "`",
        Key::Backslash => "\\",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Comma => ",",
        Key::Minus => "-",
        Key::Period => ".",
        Key::Quote => "'",
        Key::Semicolon => ";",
        Key::Slash => "/",
        Key::Equals => "=",
        other => other.name(),
    }
}

fn is_modifier_key(key: egui::Key) -> bool {
    use egui::Key;
    matches!(
        key,
        Key::ShiftLeft
            | Key::ShiftRight
            | Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::SuperLeft
            | Key::SuperRight
    )
}

/// Sets the egui theme according to the config setting.
pub fn apply_theme(ctx: &egui::Context, theme: Theme) {
    ctx.set_theme(match theme {
        Theme::System => egui::ThemePreference::System,
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    });
}

/// Sets the UI typeface. Segoe UI goes first in the proportional family,
/// with egui's fonts kept after it as a fallback for characters Segoe UI
/// lacks (☰, emoji in file names). If the file can't be loaded, the
/// default typeface stays.
pub fn apply_font(ctx: &egui::Context, font: UiFont) {
    const SEGOE_UI: &str = "Segoe UI";
    let mut fonts = egui::FontDefinitions::default();
    if font == UiFont::SegoeUi {
        if let Some(data) = platform::current::segoe_ui_font() {
            fonts.font_data.insert(
                SEGOE_UI.to_owned(),
                Arc::new(egui::FontData::from_owned(data)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, SEGOE_UI.to_owned());
        }
    }
    // New fonts take effect from the next frame.
    ctx.set_fonts(fonts);
    ctx.request_repaint();
}

/// Seconds after a second click on a selected entry's name before editing
/// starts: longer than egui's double-click window (0.3 s), equal to the
/// Windows default double-click time, so a quick double-click still opens it.
const RENAME_CLICK_DELAY: f64 = 0.5;

/// An entry's native icon in memory. The image is made at exactly the size
/// it is drawn at (see `crate::icons`); after a size change (slider, list
/// view, another screen) or a mode change, the old image, stretched, stands
/// in for the new one until it arrives.
#[derive(Default)]
struct IconSlot {
    texture: Option<IconTexture>,
    /// Size (px) the window last asked for; a (late) result for another
    /// size no longer replaces a better image.
    wanted: u32,
    /// Size (px) on its way from `IconLoader`; don't request it again.
    pending: Option<u32>,
    /// The file has no icon (or loading failed); don't retry every frame.
    missing: bool,
}

struct IconTexture {
    handle: egui::TextureHandle,
    /// Size (px) the image was made for. An image smaller than that is an
    /// icon without a larger variant, drawn without upscaling.
    made_for: u32,
    /// `App::icon_generation` at request time (Sharp/Smooth mode).
    generation: u32,
}

/// Seconds the icon size must stay put (slider) before icons are requested
/// at the new size; otherwise every slider step is a new batch of requests.
const ICON_SETTLE: f64 = 0.3;

/// State of an ongoing entry rename (the "Rename" item in the context menu).
struct Renaming {
    /// Original entry name: the key that identifies "this is the entry".
    entry_name: String,
    /// Buffer of the edited text.
    buffer: String,
    /// Whether focus was already requested for the edit field (done once, when
    /// editing starts; requesting it every frame would keep the field from
    /// losing focus, and so from detecting a click outside it/Escape).
    focus_requested: bool,
}

/// Tab rename in the tab bar (double-click or "Rename" from the menu).
struct TabRenaming {
    tab_id: String,
    buffer: String,
    focus_requested: bool,
}

/// Tab awaiting delete confirmation (modal window).
struct TabDelete {
    tab_id: String,
    /// Error from the previous attempt (e.g. folder locked); the window stays open.
    error: Option<String>,
}

/// Entries awaiting delete confirmation (Delete key / menu).
/// Names, not `Entry`: on confirmation the tab's current list is used.
struct EntryDelete {
    tab_id: String,
    names: Vec<String>,
}

/// Scrollable tab bar: state from the last frame. When the tabs don't fit,
/// the bar scrolls with the wheel and the ‹ › arrows, and ⌄ lists all
/// tabs (as in browsers).
#[derive(Default)]
struct TabStrip {
    /// Offset, visible width and full width of the tabs.
    offset: f32,
    width: f32,
    content: f32,
    /// X ranges of the tabs in content coordinates (for arrow steps).
    spans: Vec<(f32, f32)>,
    /// Offset to set in the next frame (arrows).
    scroll_to: Option<f32>,
    /// Width of the "+" button (to decide whether the tabs fit).
    plus_width: f32,
    /// Tab last scrolled into view; `None` = scroll to the current one.
    revealed: Option<String>,
}

/// Bar offset after an arrow click: to the first tab partly hidden in
/// that direction (it becomes fully visible).
fn strip_step(spans: &[(f32, f32)], offset: f32, width: f32, forward: bool) -> f32 {
    const EPS: f32 = 0.5;
    if forward {
        let edge = offset + width;
        spans
            .iter()
            .find(|(_, right)| *right > edge + EPS)
            .map_or(offset, |(_, right)| right - width)
    } else {
        spans
            .iter()
            .rev()
            .find(|(left, _)| *left < offset - EPS)
            .map_or(0.0, |(left, _)| *left)
    }
}

#[derive(Clone, Copy)]
enum Chevron {
    Left,
    Right,
    Down,
}

/// Small button with a hand-drawn arrow (the ‹ › ⌄ glyphs depend on the font).
fn chevron_button(ui: &mut egui::Ui, dir: Chevron, enabled: bool) -> egui::Response {
    let h = ui.spacing().interact_size.y;
    let button = egui::Button::new("")
        .frame_when_inactive(false)
        .min_size(egui::vec2(h * 0.9, h));
    let resp = ui.add_enabled(enabled, button);
    let color = if enabled {
        ui.style().interact(&resp).fg_stroke.color
    } else {
        ui.visuals().weak_text_color()
    };
    let c = resp.rect.center();
    let (a, b) = (3.0, 5.0);
    let points = match dir {
        Chevron::Left => [
            c + egui::vec2(a / 2.0, -b),
            c + egui::vec2(-a, 0.0),
            c + egui::vec2(a / 2.0, b),
        ],
        Chevron::Right => [
            c + egui::vec2(-a / 2.0, -b),
            c + egui::vec2(a, 0.0),
            c + egui::vec2(-a / 2.0, b),
        ],
        Chevron::Down => [
            c + egui::vec2(-b, -a / 2.0),
            c + egui::vec2(0.0, a),
            c + egui::vec2(b, -a / 2.0),
        ],
    };
    ui.painter().add(egui::Shape::line(
        points.to_vec(),
        egui::Stroke::new(1.5, color),
    ));
    resp
}

/// Tab drag payload (index in `config.tabs`). A separate type so it isn't
/// confused with entry drags (`String`).
struct TabDrag(usize);

/// Entry drag payload (the dragged entry or, if it was selected, the whole
/// selection): dropped in the panel it reorders, dropped on another tab it
/// moves the files there.
struct EntryDrag {
    /// Tab the entries come from (hovering over another tab switches the
    /// view, so it need not be the current tab).
    tab_id: String,
    /// (name, path) in display order.
    items: Vec<(String, PathBuf)>,
}

impl EntryDrag {
    fn names(&self) -> Vec<String> {
        self.items.iter().map(|(name, _)| name.clone()).collect()
    }
}

/// Rectangle selection (dragging over empty space in the panel).
struct Marquee {
    start: egui::Pos2,
    /// Selection from before the start; with Ctrl the rectangle adds to it.
    base: Vec<String>,
}

/// One undoable action (Ctrl+Z). Deletes aren't undone (the files are in
/// the Recycle Bin), nor are view/sort changes (visible right in the menu).
enum UndoStep {
    /// The tab's custom order from before the drag.
    Reorder {
        tab_id: String,
        order: Vec<String>,
    },
    Rename {
        tab_id: String,
        old_name: String,
        new_name: String,
        new_path: PathBuf,
    },
    /// Entries moved to another tab: (original path, current path).
    Move {
        from_tab: String,
        to_tab: String,
        from_order: Vec<String>,
        items: Vec<(PathBuf, PathBuf)>,
    },
    /// Files created in the tab (a Ctrl+drag copy or dropped from outside);
    /// undo moves them to the Recycle Bin.
    Create {
        tab_id: String,
        paths: Vec<PathBuf>,
        label: &'static str,
    },
    TabRename {
        tab_id: String,
        old_name: String,
    },
    /// Tab order (ids) from before the drag.
    TabOrder {
        ids: Vec<String>,
    },
}

impl UndoStep {
    fn label(&self) -> &'static str {
        match self {
            UndoStep::Reorder { .. } | UndoStep::Move { .. } => "Move",
            UndoStep::Rename { .. } | UndoStep::TabRename { .. } => "Rename",
            UndoStep::Create { label, .. } => label,
            UndoStep::TabOrder { .. } => "Move tab",
        }
    }
}

/// View settings of one tab (what the View/Sort by menu changes).
type TabSettings = (String, ViewMode, SortMode, u32);

/// Seconds between retries of a failed config save.
const SAVE_RETRY_SECS: f64 = 5.0;

fn tab_settings(config: &AppConfig) -> Vec<TabSettings> {
    config
        .tabs
        .iter()
        .map(|t| (t.id.clone(), t.view, t.sort, t.icon_size))
        .collect()
}

/// Cursor position in the window, in egui points, also while files dragged
/// from Explorer are over the window (egui gets no mouse moves then).
fn cursor_pos(ctx: &egui::Context) -> Option<egui::Pos2> {
    let [x, y] = platform::current::clipboard::cursor_in_window()?;
    let ppp = ctx.pixels_per_point();
    Some(pos2(x / ppp, y / ppp))
}

/// Whether files dragged from outside are over the window. If so, keeps
/// repainting: no mouse events arrive during such a drag.
fn files_hovered(ctx: &egui::Context) -> bool {
    let hovered = ctx.input(|i| !i.raw.hovered_files.is_empty());
    if hovered {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
    }
    hovered
}

/// How many recent actions can be undone.
const UNDO_LIMIT: usize = 10;

/// Seconds a dragged entry must hover over a tab to open it.
const TAB_HOVER_OPEN_DELAY: f64 = 0.7;

const ICON_SIZE_MIN: u32 = 24;
const ICON_SIZE_MAX: u32 = 128;
/// Preset sizes above the slider, as in Explorer (Large = 96);
/// Medium is the default size of a new tab.
const ICON_SIZE_PRESETS: [(u32, &str); 3] = [(32, "Small"), (48, "Medium"), (96, "Large")];
/// Fixed icon size in list view; the tab's size applies only to icon view
/// (the list used to take min(size, 32), so the slider affected it only
/// below 32, which was invisible and confusing).
const LIST_ICON_SIZE: f32 = 32.0;

/// What "Open file location" shows: `None`: item hidden (a .url shortcut
/// is an address, not a file); `Err`: greyed out, reason in the tooltip;
/// `Ok`: the file to show in its folder. For a .lnk shortcut that is its
/// target (as in Explorer); for a plain file in the tab, the file itself.
fn file_location(entry: &Entry) -> Option<Result<PathBuf, &'static str>> {
    let ext = entry
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("url") => None,
        // Outside Windows .lnk shortcuts aren't read; the file itself is used.
        Some("lnk") if cfg!(windows) => Some(match platform::current::shortcut_path(&entry.path) {
            None => Err("This shortcut doesn't point to a file"),
            Some(target) if !target.exists() => Err("Target not found"),
            Some(target) => Ok(target),
        }),
        _ => Some(Ok(entry.path.clone())),
    }
}

/// Icon size in screen pixels for a size in egui points.
fn icon_px(size: f32, pixels_per_point: f32) -> u32 {
    (size * pixels_per_point).round().max(1.0) as u32
}

/// A context menu that doesn't close on a click inside (e.g. when changing
/// settings: radio, checkbox, slider), only on a click outside, Escape or
/// an explicit `ui.close()` (actions like "Rename"). egui's default menu
/// closes on every click, submenus included.
/// `keyboard`: a menu opened from the keyboard, see `keyboard_popup`.
/// Returns whether the menu is open.
fn sticky_context_menu(
    response: &egui::Response,
    keyboard: Option<(egui::Pos2, bool)>,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    use egui::containers::menu::MenuConfig;
    let behavior = egui::PopupCloseBehavior::CloseOnClickOutside;
    let config = MenuConfig::new().close_behavior(behavior);
    let popup = egui::Popup::context_menu(response)
        .close_behavior(behavior)
        .info(
            egui::UiStackInfo::new(egui::UiKind::Menu)
                .with_tag_value(MenuConfig::MENU_CONFIG_TAG, config),
        );
    keyboard_popup(popup, keyboard).show(add_contents).is_some()
}

/// Context menu opened from the keyboard (Shift+F10 / Menu key):
/// `Some((place, open_now))` pins it at that place (instead of at the
/// pointer) and opens it if `open_now`. `None`: a normal right-click menu.
fn keyboard_popup(popup: egui::Popup<'_>, keyboard: Option<(egui::Pos2, bool)>) -> egui::Popup<'_> {
    match keyboard {
        None => popup,
        Some((pos, open_now)) => {
            let popup = popup.at_position(pos);
            if open_now {
                popup.open_memory(Some(egui::SetOpenCommand::Bool(true)))
            } else {
                popup
            }
        }
    }
}

/// With Ctrl held a drop copies; the cursor shows that.
fn show_copy_cursor(ctx: &egui::Context) {
    if ctx.input(|i| i.modifiers.ctrl) {
        ctx.set_cursor_icon(egui::CursorIcon::Copy);
    }
}

/// Like `Response::dnd_release_payload`, but doesn't destroy a payload of
/// another type. `DragAndDrop::take_payload` takes the payload first and
/// checks the type only then, so a tab checking "was a tab dropped?"
/// discarded an entry being dropped on it along the way.
fn release_payload<T: std::any::Any + Send + Sync>(
    response: &egui::Response,
) -> Option<std::sync::Arc<T>> {
    release_payload_if(response, |_: &T| true)
}

/// Like `release_payload`, but takes the payload only if it passes `accept`;
/// otherwise it stays for another receiver (e.g. panel background vs entry).
fn release_payload_if<T: std::any::Any + Send + Sync>(
    response: &egui::Response,
    accept: impl Fn(&T) -> bool,
) -> Option<std::sync::Arc<T>> {
    let accepted = egui::DragAndDrop::payload::<T>(&response.ctx).is_some_and(|p| accept(&p));
    if accepted {
        response.dnd_release_payload::<T>()
    } else {
        None
    }
}

/// Context menu opened from the keyboard: for entry `target` or (`None`)
/// for empty panel space. `opened`: already open (later frames only keep
/// it open, in the same place).
struct KeyboardMenu {
    target: Option<String>,
    opened: bool,
}

/// What a movement key does to the selection.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NavMode {
    /// Selects only the target entry.
    Select,
    /// Shift: range from the anchor.
    Extend,
    /// Ctrl: moves only the cursor, the selection stays (Ctrl+Space changes it).
    MoveCursor,
}

/// Jump by name (typing on the list, as in Explorer): index of the entry
/// whose name starts with `typed` (case-insensitive), searched cyclically
/// from the entry under the cursor. A first letter, or the same letter
/// repeated ("ccc"), searches from the *next* entry, so repeated presses
/// cycle through entries with that letter. A longer string searches from
/// the current one, so typing more letters doesn't leave an entry that matches.
fn jump_target(names: &[&str], cursor: Option<usize>, typed: &str) -> Option<usize> {
    let typed = typed.to_lowercase();
    let mut chars = typed.chars();
    let first = chars.next()?;
    let repeated = chars.all(|c| c == first);
    let (prefix, start) = if repeated {
        (first.to_string(), cursor.map_or(0, |c| c + 1))
    } else {
        (typed, cursor.unwrap_or(0))
    };
    let count = names.len();
    (0..count)
        .map(|k| (start + k) % count)
        .find(|&i| names[i].to_lowercase().starts_with(&prefix))
}

/// Key that moves the cursor over entries.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Nav {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

/// Index of the entry the cursor moves to from `cur`, as in Explorer.
/// `slots` are the entry rects in display order; a row is the entries with
/// the same vertical center (in list view each entry is its own row).
/// Up/Down: the horizontally nearest entry in the adjacent row (into an
/// incomplete last row: the last entry). PageUp/PageDown: the row at most
/// `page` (view height) away in that direction, at least the adjacent one.
/// Left/Right in the grid: previous/next entry (wrapping to the adjacent
/// row); in the list they do nothing.
fn nav_target(slots: &[egui::Rect], cur: usize, nav: Nav, list_view: bool, page: f32) -> usize {
    const SAME_ROW: f32 = 1.0;
    let last = slots.len() - 1;
    let here = slots[cur].center();
    let vertical = |down: bool, max_dist: f32| {
        // Row centers in the direction of movement, nearest first.
        let mut rows: Vec<f32> = slots
            .iter()
            .map(|r| r.center().y)
            .filter(|&y| {
                if down {
                    y > here.y + SAME_ROW
                } else {
                    y < here.y - SAME_ROW
                }
            })
            .collect();
        rows.sort_by(|a, b| if down { a.total_cmp(b) } else { b.total_cmp(a) });
        rows.dedup_by(|a, b| (*a - *b).abs() < SAME_ROW);
        let row = rows
            .iter()
            .copied()
            .take_while(|y| (y - here.y).abs() <= max_dist)
            .last()
            .or(rows.first().copied());
        row.and_then(|row_y| {
            (0..slots.len())
                .filter(|&i| (slots[i].center().y - row_y).abs() < SAME_ROW)
                .min_by(|&a, &b| {
                    let dx = |i: usize| (slots[i].center().x - here.x).abs();
                    dx(a).total_cmp(&dx(b))
                })
        })
        .unwrap_or(cur)
    };
    match nav {
        Nav::Home => 0,
        Nav::End => last,
        Nav::Left | Nav::Right if list_view => cur,
        Nav::Left => cur.saturating_sub(1),
        Nav::Right => (cur + 1).min(last),
        Nav::Up => vertical(false, 0.0),
        Nav::Down => vertical(true, 0.0),
        Nav::PageUp => vertical(false, page),
        Nav::PageDown => vertical(true, page),
    }
}

/// Position in the order for entries `moved` (moved as a block) dropped at
/// panel point `p` (over another entry or in empty space; both computed the
/// same way, from the position).
/// `names`/`slots` are the entries and their rects in display order (by
/// rows in icon view, in a column in list view); `gap` is the spacing
/// between them. Over an entry its half decides: left/top = before, right/bottom = after.
/// Returns the name of the entry to insert before (`None` = at the end) and
/// the insertion line segment, or `None` if the drop would change nothing
/// (e.g. right next to the dragged entry itself): then there's no line.
fn drop_slot<'a>(
    names: &'a [String],
    slots: &[egui::Rect],
    moved: &[String],
    p: egui::Pos2,
    list_view: bool,
    gap: egui::Vec2,
) -> Option<(Option<&'a str>, [egui::Pos2; 2])> {
    let others: Vec<(&'a str, egui::Rect)> = names
        .iter()
        .zip(slots)
        .filter(|(name, _)| !moved.contains(name))
        .map(|(name, rect)| (name.as_str(), *rect))
        .collect();
    // An entry is "before" the pointer in reading order: its whole row is
    // higher, or it's in the same row and left of the pointer.
    let is_before = |r: &egui::Rect| {
        if list_view {
            r.center().y < p.y
        } else {
            r.bottom() < p.y || (r.top() <= p.y && r.center().x < p.x)
        }
    };
    let index = others.iter().take_while(|(_, r)| is_before(r)).count();
    // Inserting at the current place = no change, so no line either.
    let target = others.get(index).map(|(name, _)| *name);
    if entries::moved_order(names, moved, target) == names {
        return None;
    }
    // The line halfway between the neighbors.
    let before_line = |r: egui::Rect| {
        if list_view {
            let y = r.top() - gap.y / 2.0;
            [pos2(r.left(), y), pos2(r.right(), y)]
        } else {
            let x = r.left() - gap.x / 2.0;
            [pos2(x, r.top()), pos2(x, r.bottom())]
        }
    };
    let after_line = |r: egui::Rect| {
        if list_view {
            let y = r.bottom() + gap.y / 2.0;
            [pos2(r.left(), y), pos2(r.right(), y)]
        } else {
            let x = r.right() + gap.x / 2.0;
            [pos2(x, r.top()), pos2(x, r.bottom())]
        }
    };
    let prev = index
        .checked_sub(1)
        .and_then(|i| others.get(i))
        .map(|(_, r)| *r);
    let next = others.get(index).map(|(_, r)| *r);
    let line = match (prev, next) {
        // Pointer at the end of a row and the next entry is on the next
        // row: the line goes after the last entry of this row, not at the
        // start of the next (same place in the order, but where the pointer is).
        (Some(prev), Some(next))
            if !list_view && next.top() > prev.bottom() && p.y <= prev.bottom() =>
        {
            after_line(prev)
        }
        (_, Some(next)) => before_line(next),
        (Some(prev), None) => after_line(prev),
        (None, None) => return None,
    };
    Some((target, line))
}

pub struct App {
    config: AppConfig,
    current_tab: usize,
    /// Last known window geometry (position, size), saved every frame so
    /// `on_exit` (which gets no `ctx`) has something to persist.
    pending_geometry: Option<([f32; 2], [f32; 2])>,
    /// Whether we already checked that the loaded geometry fits the current
    /// monitor (done once, right after startup; we don't want to "fix" a
    /// window the user later dragged off screen themselves).
    bounds_checked: bool,
    /// Entry currently being renamed via "Rename".
    renaming: Option<Renaming>,
    /// Selected entries (names), as in Explorer: a click selects one,
    /// Ctrl+click adds/removes, Shift+click selects a range from `anchor`,
    /// dragging over empty space selects with a rectangle.
    /// A second (slow) click on the name of the only selected entry renames it.
    selected: Vec<String>,
    /// Range anchor for Shift+click (the last plain/Ctrl click).
    anchor: Option<String>,
    /// Keyboard cursor: the entry arrow keys count from (last clicked or
    /// reached with an arrow). Usually equal to `anchor`; they diverge on
    /// Shift+click / Shift+arrow.
    cursor: Option<String>,
    /// Entry to scroll into view in the next frame (after an arrow move
    /// outside the visible part of the panel).
    scroll_to: Option<String>,
    /// Whether to draw a dashed frame on the entry under the cursor: after
    /// keyboard use (as in Explorer); a mouse click hides it.
    show_focus: bool,
    /// Search (Ctrl+F): `None`: field hidden; otherwise the typed text that
    /// filters the current tab's entries.
    search: Option<String>,
    /// The search field should get focus (with its text selected) this frame.
    search_focus: bool,
    /// Enter / Down arrow in the search field: select the first result.
    search_to_list: bool,
    /// Typing on the list jumps to the entry with that name: the typed letters
    /// and the time of the last one (after a pause the buffer starts over).
    jump: (String, f64),
    /// Context menu opened from the keyboard (Shift+F10 / Menu key).
    keyboard_menu: Option<KeyboardMenu>,
    /// Whether some menu was open at the start of the frame; keys (Escape,
    /// Enter, arrows) then belong to it, not to the entry list.
    popup_open: bool,
    /// Shortcut targets for tooltips (path and file mtime → target).
    targets: HashMap<(PathBuf, Option<std::time::SystemTime>), Option<String>>,
    marquee: Option<Marquee>,
    /// Scheduled start of a rename: (entry name, start time). We wait longer
    /// than a double-click so a double-click still opens the entry instead of
    /// starting the rename.
    pending_rename: Option<(String, f64)>,
    tab_renaming: Option<TabRenaming>,
    tab_delete: Option<TabDelete>,
    entry_delete: Option<EntryDelete>,
    /// Tab a dragged entry is held over, and since when.
    drag_hover_tab: Option<(usize, f64)>,
    /// Tab name rects from the last frame (id, rect); files dropped from
    /// outside go to the tab whose name they landed on.
    tab_rects: Vec<(String, egui::Rect)>,
    tab_strip: TabStrip,
    /// Tab view settings as of the last save; a change in the menu
    /// (View/Sort by/icon size) saves the config right away.
    saved_settings: Vec<TabSettings>,
    /// The last config save failed; `save_changed_settings` retries it at
    /// `save_retry_at` (egui time) until one succeeds.
    unsaved: bool,
    /// (clipboard sequence number, whether its text is web addresses), so the
    /// Paste menu item doesn't read the clipboard every frame.
    paste_urls_cache: Option<(u32, bool)>,
    save_retry_at: f64,
    /// egui time of the current frame, for code without a `ctx` at hand.
    now: f64,
    /// Recent undoable actions (newest last).
    undo: Vec<UndoStep>,
    /// Message in the status bar (e.g. "can't undo") and until when to show it.
    status: Option<(String, f64)>,
    /// Whether the theme was already re-sent to the window after the first
    /// focus (see `refresh_title_bar`).
    title_bar_refreshed: bool,
    /// Whether the tray icon works (then the menu has "Minimize to tray").
    tray_ready: bool,
    /// Whether the global window-restore shortcut is registered.
    hotkey_ok: bool,
    /// Shortcut recording in progress ("Shortcut" button in the ☰ menu): the
    /// next key press with a modifier becomes the new shortcut.
    hotkey_capture: bool,
    /// Cache of native icon textures, so they aren't pulled from the shell every frame.
    icons: HashMap<PathBuf, IconSlot>,
    /// Bumped on icon mode change; results of older requests are ignored.
    icon_generation: u32,
    /// Icon size (px) drawn last and since when (egui time); see
    /// `ICON_SETTLE`.
    icon_px: (u32, f64),
    /// Whether `icon_px` has held long enough to request icons at that size.
    icon_px_settled: bool,
    /// Whether the on-disk icon cache was already cleaned (in the first
    /// frame, once the screen scale is known).
    icons_pruned: bool,
    /// Extracts icons in the background (with an on-disk cache) so the window
    /// doesn't block; pulling an icon from the shell (COM, GDI) is too slow
    /// for the UI thread.
    icon_loader: IconLoader,
    /// Entries cut with Ctrl+X (drawn dimmed) and the clipboard sequence
    /// number at cut time; when the clipboard changes, the cut is dropped.
    cut: Option<(u32, Vec<PathBuf>)>,
}

/// Id of a new tab (and its folder name): creation time in ms, with "-1",
/// "-2"… if taken. Independent of the name, so renaming a tab doesn't
/// touch its folder; this also applies to the first tab, "Main".
fn new_tab_id(config: &AppConfig) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    (0u32..)
        .map(|n| {
            if n == 0 {
                format!("{stamp}")
            } else {
                format!("{stamp}-{n}")
            }
        })
        .find(|id| {
            !config.tabs.iter().any(|t| &t.id == id)
                && !config::tab_dir(id).is_some_and(|d| d.exists())
        })
        .unwrap_or_else(|| stamp.to_string())
}

impl App {
    pub fn new(mut config: AppConfig, ctx: &egui::Context) -> Self {
        if config.tabs.is_empty() {
            let id = new_tab_id(&config);
            config.tabs.push(Tab::new(id, "Main"));
        }
        let icon_loader = IconLoader::new(ctx, config.ui.icon_cache);
        // Tab open at the last close (if it still exists).
        let current_tab = config
            .ui
            .last_tab
            .as_ref()
            .and_then(|id| config.tabs.iter().position(|t| &t.id == id))
            .unwrap_or(0);
        App {
            saved_settings: tab_settings(&config),
            unsaved: false,
            paste_urls_cache: None,
            save_retry_at: 0.0,
            now: 0.0,
            hotkey_capture: false,
            config,
            current_tab,
            pending_geometry: None,
            bounds_checked: false,
            renaming: None,
            selected: Vec::new(),
            anchor: None,
            cursor: None,
            scroll_to: None,
            show_focus: false,
            search: None,
            search_focus: false,
            search_to_list: false,
            jump: (String::new(), 0.0),
            keyboard_menu: None,
            popup_open: false,
            targets: HashMap::new(),
            marquee: None,
            pending_rename: None,
            tab_renaming: None,
            tab_delete: None,
            entry_delete: None,
            drag_hover_tab: None,
            tab_rects: Vec::new(),
            tab_strip: TabStrip::default(),
            undo: Vec::new(),
            status: None,
            title_bar_refreshed: false,
            tray_ready: false,
            hotkey_ok: false,
            icons: HashMap::new(),
            icon_generation: 0,
            icon_px: (0, 0.0),
            icon_px_settled: false,
            icons_pruned: false,
            icon_loader,
            cut: None,
        }
    }

    /// Result of `platform::current::tray::init`: `Err`: no tray (no tray
    /// settings in the menu); `Ok(Some(..))`: tray works, the shortcut doesn't.
    pub fn with_tray(mut self, tray: Result<Option<String>, String>) -> Self {
        if let Ok(warning) = tray {
            self.tray_ready = true;
            self.hotkey_ok = warning.is_none();
            self.status = warning.map(|message| (message, 10.0));
        }
        self
    }

    /// A startup message (settings file problem, recovered tabs), shown for
    /// 20 s; it takes the place of a hotkey warning from `with_tray`.
    pub fn with_notice(mut self, notice: Option<String>) -> Self {
        if let Some(message) = notice {
            self.status = Some((message, 20.0));
        }
        self
    }

    /// Starts recording a shortcut. The current shortcut is released meanwhile;
    /// otherwise pressing it would hide the window instead of being recorded.
    fn start_hotkey_capture(&mut self) {
        self.hotkey_capture = true;
        platform::current::tray::set_capturing(true);
        let _ = platform::current::tray::set_hotkey("");
    }

    /// Ends recording: `Some`: new shortcut ("" = none), `None`: cancelled.
    /// If the new one can't be set, the previous one is restored.
    fn finish_hotkey_capture(&mut self, new: Option<String>, now: f64) {
        self.hotkey_capture = false;
        platform::current::tray::set_capturing(false);
        if let Some(text) = new {
            match platform::current::tray::set_hotkey(&text) {
                Ok(()) => {
                    self.hotkey_ok = true;
                    self.config.ui.hotkey = text;
                    self.status = None;
                    let _ = self.save_config();
                    return;
                }
                Err(err) => {
                    self.status = Some((format!("Couldn't set shortcut: {err}"), now + 6.0));
                }
            }
        }
        self.hotkey_ok = platform::current::tray::set_hotkey(&self.config.ui.hotkey).is_ok();
    }

    /// Collects icons that have meanwhile finished extracting in the background.
    fn drain_icon_results(&mut self) {
        while let Some(result) = self.icon_loader.try_recv() {
            let request = result.request;
            if request.generation != self.icon_generation {
                continue;
            }
            let slot = self.icons.entry(request.path).or_default();
            if slot.pending == Some(request.px) {
                slot.pending = None;
            }
            match result.texture {
                Some(handle) if request.px == slot.wanted || slot.texture.is_none() => {
                    slot.texture = Some(IconTexture {
                        handle,
                        made_for: request.px,
                        generation: request.generation,
                    });
                }
                Some(_) => {}
                None => slot.missing = true,
            }
        }
    }

    /// Records the icon size (px) drawn this frame; a new size "settles"
    /// after `ICON_SETTLE` s; until then `icon_texture` doesn't request
    /// icons that already have a stand-in image.
    fn track_icon_px(&mut self, ctx: &egui::Context, px: u32) {
        let now = ctx.input(|i| i.time);
        if self.icon_px.0 != px {
            self.icon_px = (px, now);
        }
        let waited = now - self.icon_px.1;
        self.icon_px_settled = waited >= ICON_SETTLE;
        if !self.icon_px_settled {
            ctx.request_repaint_after_secs((ICON_SETTLE - waited) as f32);
        }
    }

    /// An entry's native icon to draw at size `px` (screen pixels) and the
    /// size (px) to draw it at 1:1; `None`: a stand-in image, stretched to
    /// fill the space. A missing one (or one in another size or mode) is
    /// requested from `IconLoader`; it arrives in a later frame.
    fn icon_texture(
        &mut self,
        path: &std::path::Path,
        px: u32,
    ) -> Option<(egui::TextureHandle, Option<u32>)> {
        let generation = self.icon_generation;
        let slot = self.icons.entry(path.to_path_buf()).or_default();
        let current = slot
            .texture
            .as_ref()
            .is_some_and(|t| t.made_for == px && t.generation == generation);
        let may_request = self.icon_px_settled || slot.texture.is_none();
        if !current && !slot.missing && slot.pending != Some(px) && may_request {
            slot.wanted = px;
            slot.pending = Some(px);
            self.icon_loader.request(IconRequest {
                path: path.to_path_buf(),
                px,
                mode: self.config.ui.icon_mode,
                generation,
            });
        }
        let texture = slot.texture.as_ref()?;
        let [w, h] = texture.handle.resolution();
        let texture_px = w.max(h) as u32;
        let exact = (texture.made_for == px || texture_px < texture.made_for).then_some(texture_px);
        Some((texture.handle.clone(), exact))
    }

    /// After an icon mode change: request all again; current images stay
    /// as stand-ins.
    fn reset_icons(&mut self) {
        self.icon_generation = self.icon_generation.wrapping_add(1);
        for slot in self.icons.values_mut() {
            slot.pending = None;
            slot.missing = false;
        }
    }

    /// Cleans the on-disk icon cache once, in the first frame, when the
    /// screen scale is known (icon sizes in pixels depend on it).
    fn prune_icon_cache(&mut self, ctx: &egui::Context) {
        if self.icons_pruned {
            return;
        }
        self.icons_pruned = true;
        let sharp = self.config.ui.icon_mode == IconMode::Sharp;
        let ppp = ctx.pixels_per_point();
        let tabs = self
            .config
            .tabs
            .iter()
            .map(|tab| {
                let sizes = if sharp {
                    [tab.icon_size as f32, LIST_ICON_SIZE]
                        .map(|size| icon_px(size, ppp))
                        .to_vec()
                } else {
                    Vec::new()
                };
                (tab.id.clone(), sizes)
            })
            .collect();
        self.icon_loader.prune(tabs);
    }

    /// Records the current window geometry and, once at startup, checks
    /// whether the position/size loaded from the config fit the current
    /// monitor. Catches a config moved from another computer (bigger screen,
    /// other resolution): if the window would fall outside the visible area
    /// or be larger than the monitor, it is moved back into view.
    ///
    /// The position is always the corner of the window _with its frame_
    /// (`outer_rect`, which `with_position`/`OuterPosition` work on), and the
    /// size is always the _content_ area (`inner_rect`, matching
    /// `with_inner_size`/`InnerSize`); mixing the two made the window grow by
    /// the frame thickness on every restart (we saved the size with the frame
    /// and restored it as the content size).
    fn track_geometry(&mut self, ctx: &egui::Context) {
        // First we only READ state (inside `ctx.input`), sending nothing:
        // `send_viewport_cmd` called from within the `ctx.input(|i| ...)` closure
        // is a deadlock (same RwLock), which an egui debug build detects after
        // 10s and deliberately panics on. Commands are built here as values and
        // sent only after leaving the closure.
        let mut reposition_cmd = None;
        let mut resize_cmd = None;

        ctx.input(|i| {
            let viewport = i.viewport();
            let Some(outer) = viewport.outer_rect.or(viewport.inner_rect) else {
                return;
            };
            let inner = viewport.inner_rect.unwrap_or(outer);
            self.pending_geometry =
                Some(([outer.min.x, outer.min.y], [inner.width(), inner.height()]));

            if self.bounds_checked {
                return;
            }
            self.bounds_checked = true;

            let Some(monitor) = viewport.monitor_size else {
                return;
            };

            let visible_on_monitor = outer.left() < monitor.x
                && outer.right() > 0.0
                && outer.top() < monitor.y
                && outer.bottom() > 0.0;
            if !visible_on_monitor {
                reposition_cmd = Some(ViewportCommand::OuterPosition(pos2(40.0, 40.0)));
            }

            let margin = 40.0;
            let max_w = (monitor.x - margin).max(300.0);
            let max_h = (monitor.y - margin).max(300.0);
            if inner.width() > monitor.x || inner.height() > monitor.y {
                resize_cmd = Some(ViewportCommand::InnerSize(vec2(
                    inner.width().min(max_w),
                    inner.height().min(max_h),
                )));
            }
        });

        if let Some(cmd) = reposition_cmd {
            ctx.send_viewport_cmd(cmd);
        }
        if let Some(cmd) = resize_cmd {
            ctx.send_viewport_cmd(cmd);
        }
    }

    /// Takes files dropped this frame and adds them to the current tab as
    /// shortcuts (or copies them if they're already shortcuts).
    /// Files dropped on a tab name go to that tab; anywhere else, to the
    /// current tab.
    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if dropped.is_empty() {
            return;
        }
        let Some(tab_id) = self.tab_under_cursor(ctx).or_else(|| self.current_tab_id()) else {
            return;
        };
        self.add_external(ctx, &tab_id, &dropped, "Add");
    }

    /// Tab (from the last frame's tab bar) under the cursor.
    fn tab_under_cursor(&self, ctx: &egui::Context) -> Option<String> {
        let pos = cursor_pos(ctx)?;
        self.tab_rects
            .iter()
            .find(|(_, rect)| rect.contains(pos))
            .map(|(id, _)| id.clone())
    }

    /// Adds files from outside (dropped, pasted) to tab `tab_id` and, as in
    /// Explorer, selects them if it's the current tab.
    fn add_external(
        &mut self,
        ctx: &egui::Context,
        tab_id: &str,
        sources: &[PathBuf],
        label: &'static str,
    ) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for source in sources {
            match entries::add_external(tab_id, source) {
                Ok(path) => paths.push(path),
                Err(err) => {
                    let until = ctx.input(|i| i.time) + 6.0;
                    let name = entries::display_name(source);
                    self.status = Some((format!("Couldn't add \"{name}\": {err}"), until));
                }
            }
        }
        self.added(tab_id, paths, label)
    }

    /// Ctrl+V with web addresses as text: a .url shortcut for each.
    fn add_urls(&mut self, ctx: &egui::Context, tab_id: &str, urls: &[String]) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        for url in urls {
            match entries::add_url(tab_id, url) {
                Ok(path) => paths.push(path),
                Err(err) => {
                    let until = ctx.input(|i| i.time) + 6.0;
                    self.status = Some((format!("Couldn't add \"{url}\": {err}"), until));
                }
            }
        }
        self.added(tab_id, paths, "Paste")
    }

    /// After adding entries: selects them if it's the current tab and makes
    /// the addition undoable.
    fn added(&mut self, tab_id: &str, paths: Vec<PathBuf>, label: &'static str) -> Vec<PathBuf> {
        if paths.is_empty() {
            return paths;
        }
        if self.current_tab_id().as_deref() == Some(tab_id) {
            self.selected = paths.iter().map(|p| entries::display_name(p)).collect();
            self.set_anchor(self.selected.first().cloned());
        }
        self.push_undo(UndoStep::Create {
            tab_id: tab_id.to_string(),
            paths: paths.clone(),
            label,
        });
        paths
    }

    /// Ctrl+C / Ctrl+X: selected entries to the clipboard, as files (as in
    /// Explorer).
    fn copy_selection(&mut self, ctx: &egui::Context, cut: bool) {
        let Some(tab) = self.config.tabs.get(self.current_tab) else {
            return;
        };
        let paths: Vec<PathBuf> = entries::list(tab)
            .into_iter()
            .filter(|e| self.is_selected(&e.name))
            .map(|e| e.path)
            .collect();
        self.put_on_clipboard(ctx, paths, cut);
    }

    /// Puts files on the clipboard; on cut it remembers them to draw them
    /// dimmed while they stay on the clipboard.
    fn put_on_clipboard(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, cut: bool) {
        use platform::current::clipboard;
        if paths.is_empty() {
            return;
        }
        match clipboard::copy_files(&paths, cut) {
            Ok(()) => self.cut = cut.then(|| (clipboard::sequence(), paths)),
            Err(err) => {
                let until = ctx.input(|i| i.time) + 6.0;
                let what = if cut { "cut" } else { "copy" };
                self.status = Some((format!("Couldn't {what}: {err}"), until));
            }
        }
    }

    /// Whether Paste has something to add: files, or text that is web
    /// addresses. The text check is cached per clipboard change, since the
    /// menu asks every frame.
    fn can_paste(&mut self) -> bool {
        use platform::current::clipboard;
        if clipboard::has_files() {
            return true;
        }
        let seq = clipboard::sequence();
        match self.paste_urls_cache {
            Some((cached, has)) if cached == seq => has,
            _ => {
                let has = clipboard::text().is_some_and(|t| !entries::urls_in_text(&t).is_empty());
                self.paste_urls_cache = Some((seq, has));
                has
            }
        }
    }

    /// Ctrl+V: files from the clipboard into the current tab. Copied ones as
    /// copies/shortcuts (`add_external`); ones cut in CrateL are moved from
    /// their tab, then the clipboard is cleared, as in Explorer. Without
    /// files, text that is web addresses (one per line) becomes .url shortcuts.
    fn paste(&mut self, ctx: &egui::Context) {
        use platform::current::clipboard;
        let files = clipboard::files();
        let Some(tab_id) = self.current_tab_id() else {
            return;
        };
        if files.is_empty() {
            let urls = clipboard::text()
                .map(|t| entries::urls_in_text(&t))
                .unwrap_or_default();
            if !urls.is_empty() {
                self.add_urls(ctx, &tab_id, &urls);
            }
            return;
        }
        if !clipboard::is_cut() {
            self.add_external(ctx, &tab_id, &files, "Paste");
            return;
        }
        // Files cut in Explorer only get a shortcut; we don't touch them.
        let (own, outside): (Vec<PathBuf>, Vec<PathBuf>) =
            files.into_iter().partition(|p| entries::is_tab_entry(p));
        let mut selected: Vec<String> = self
            .add_external(ctx, &tab_id, &outside, "Paste")
            .iter()
            .map(|p| entries::display_name(p))
            .collect();

        // (source tab, its custom order, moved files)
        type MovedFrom = (String, Vec<String>, Vec<(PathBuf, PathBuf)>);
        let mut moves: Vec<MovedFrom> = Vec::new();
        for path in own {
            // Pasting into the same tab changes nothing.
            let Some(from) = entries::tab_of(&path).filter(|t| *t != tab_id) else {
                continue;
            };
            let index = match moves.iter().position(|(t, ..)| *t == from) {
                Some(i) => i,
                None => {
                    let order = entries::manual_order(&from);
                    moves.push((from.clone(), order, Vec::new()));
                    moves.len() - 1
                }
            };
            let name = entries::display_name(&path);
            match entries::move_to_tab(&from, &name, &path, &tab_id) {
                Ok(dest) => {
                    self.icons.remove(&path);
                    selected.push(entries::display_name(&dest));
                    moves[index].2.push((path, dest));
                }
                Err(err) => {
                    let until = ctx.input(|i| i.time) + 6.0;
                    self.status = Some((format!("Couldn't move \"{name}\": {err}"), until));
                }
            }
        }
        let moved_any = moves.iter().any(|(.., items)| !items.is_empty());
        for (from_tab, from_order, items) in moves {
            if !items.is_empty() {
                self.push_undo(UndoStep::Move {
                    from_tab,
                    to_tab: tab_id.clone(),
                    from_order,
                    items,
                });
            }
        }
        if moved_any {
            clipboard::clear();
            self.cut = None;
        }
        if !selected.is_empty() {
            self.selected = selected;
            self.set_anchor(self.selected.first().cloned());
        }
    }

    fn current_tab_id(&self) -> Option<String> {
        self.config.tabs.get(self.current_tab).map(|t| t.id.clone())
    }

    fn push_undo(&mut self, step: UndoStep) {
        self.undo.push(step);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    /// Undoes the last action. Overwrites nothing: if e.g. the original name
    /// is already taken, shows a message and the action is dropped from history.
    fn undo(&mut self, ctx: &egui::Context) {
        let Some(step) = self.undo.pop() else {
            return;
        };
        let current = self.current_tab_id();
        let mut restored: Vec<String> = Vec::new();
        let result = match step {
            UndoStep::Reorder { tab_id, order } => entries::set_order(&tab_id, order),
            UndoStep::Rename {
                tab_id,
                old_name,
                new_name,
                new_path,
            } => entries::rename(&tab_id, &new_name, &new_path, &old_name).map(|_| {
                if current.as_ref() == Some(&tab_id) {
                    restored.push(old_name);
                }
            }),
            UndoStep::Move {
                from_tab,
                to_tab,
                from_order,
                items,
            } => {
                let mut first_error = None;
                for (original, now) in items.iter().rev() {
                    let name = entries::display_name(now);
                    match entries::move_back(&to_tab, &name, now, &from_tab, original) {
                        Ok(()) => {
                            self.icons.remove(now);
                            if current.as_ref() == Some(&from_tab) {
                                restored.push(entries::display_name(original));
                            }
                        }
                        Err(err) => {
                            first_error.get_or_insert(err);
                        }
                    }
                }
                let order = entries::set_order(&from_tab, from_order);
                first_error.map_or(order, Err)
            }
            UndoStep::Create { tab_id, paths, .. } => {
                let mut first_error = None;
                // A file that no longer exists (deleted later) is just skipped.
                for path in paths.iter().filter(|p| p.exists()) {
                    if let Err(err) = entries::delete_path(&tab_id, path) {
                        first_error.get_or_insert(err);
                    }
                    self.icons.remove(path);
                }
                first_error.map_or(Ok(()), Err)
            }
            UndoStep::TabRename { tab_id, old_name } => {
                match self.config.tabs.iter_mut().find(|t| t.id == tab_id) {
                    Some(tab) => {
                        tab.name = old_name;
                        // A failed save has its own message and retry.
                        let _ = self.save_config();
                        Ok(())
                    }
                    None => Err(std::io::Error::other("the tab no longer exists")),
                }
            }
            UndoStep::TabOrder { ids } => {
                let current_id = current.clone();
                // Stable sort: tabs outside the saved order (added later)
                // stay at the end, in their own order.
                self.config
                    .tabs
                    .sort_by_key(|t| ids.iter().position(|id| *id == t.id).unwrap_or(usize::MAX));
                self.current_tab = self
                    .config
                    .tabs
                    .iter()
                    .position(|t| Some(&t.id) == current_id.as_ref())
                    .unwrap_or(0);
                let _ = self.save_config();
                Ok(())
            }
        };
        if !restored.is_empty() {
            self.selected = restored;
            self.set_anchor(self.selected.first().cloned());
        }
        if let Err(err) = result {
            let until = ctx.input(|i| i.time) + 5.0;
            self.status = Some((format!("Couldn't undo: {err}"), until));
        }
    }

    fn open_entry(&self, tab_id: &str, entry: &Entry) {
        // A .url opens its address directly (see `entries::web_address`).
        match entries::web_address(&entry.path) {
            Some(url) => platform::current::open_url(&url),
            None => platform::current::open_path(&entry.path),
        }
        entries::record_use(tab_id, &entry.name);
    }

    fn is_selected(&self, name: &str) -> bool {
        self.selected.iter().any(|n| n == name)
    }

    fn select_only(&mut self, name: &str) {
        self.selected = vec![name.to_string()];
        self.set_anchor(Some(name.to_string()));
    }

    /// New range anchor; the keyboard cursor moves with it (only
    /// Shift+click / Shift+arrow move the cursor alone).
    fn set_anchor(&mut self, name: Option<String>) {
        self.cursor = name.clone();
        self.anchor = name;
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.set_anchor(None);
        self.pending_rename = None;
    }

    /// Arrows / Home / End / PageUp / PageDown: moves the cursor to the entry
    /// given by `nav_target` and selects it (with Shift: a range from the
    /// anchor; with Ctrl: only the cursor, as in Explorer).
    /// `slots` are this frame's entry rects, `page` the height of the visible
    /// part of the panel.
    fn apply_nav(
        &mut self,
        ctx: &egui::Context,
        (nav, mode): (Nav, NavMode),
        names: &[String],
        slots: &[egui::Rect],
        list_view: bool,
        page: f32,
    ) {
        if names.is_empty() || names.len() != slots.len() {
            return;
        }
        let position = |name: &str| names.iter().position(|n| n == name);
        let current = self.cursor.as_deref().and_then(position);
        let target = match (current, nav) {
            (Some(cur), _) => nav_target(slots, cur, nav, list_view, page),
            // Without a cursor the first press selects the first entry
            // (End: the last).
            (None, Nav::End) => names.len() - 1,
            (None, _) => 0,
        };
        let name = names[target].clone();
        if mode == NavMode::MoveCursor {
            self.cursor = Some(name.clone());
        } else if mode == NavMode::Extend {
            let from = self
                .anchor
                .as_deref()
                .and_then(position)
                .or(current)
                .unwrap_or(target);
            self.anchor = Some(names[from].clone());
            self.selected = names[from.min(target)..=from.max(target)].to_vec();
            self.cursor = Some(name.clone());
        } else {
            self.select_only(&name);
        }
        self.pending_rename = None;
        self.scroll_to = Some(name);
        self.show_focus = true;
        ctx.request_repaint();
    }

    /// Position of the keyboard menu if it's for `target` (`None`: empty panel
    /// space), and whether to open it this frame (only the first time).
    fn keyboard_menu_anchor(
        &mut self,
        target: Option<&str>,
        pos: impl FnOnce() -> egui::Pos2,
    ) -> Option<(egui::Pos2, bool)> {
        let menu = self.keyboard_menu.as_mut()?;
        if menu.target.as_deref() != target {
            return None;
        }
        let open_now = !menu.opened;
        menu.opened = true;
        Some((pos(), open_now))
    }

    /// Description of an entry's target for the tooltip (cached; changing the
    /// shortcut file, e.g. in "Properties", changes its mtime, so it's re-read).
    fn entry_target(&mut self, entry: &Entry) -> Option<String> {
        self.targets
            .entry((entry.path.clone(), entry.modified))
            .or_insert_with(|| entries::target_description(&entry.path))
            .clone()
    }

    /// Typing on the list (no text field focused): jump to the entry whose
    /// name starts with the typed letters; see `jump_target`.
    /// After a pause longer than `JUMP_RESET` the buffer starts over.
    fn type_to_jump(&mut self, ctx: &egui::Context, typed: &str, entry_list: &[Entry]) {
        const JUMP_RESET: f64 = 1.0;
        let now = ctx.input(|i| i.time);
        let (buffer, last) = &mut self.jump;
        if now - *last > JUMP_RESET {
            buffer.clear();
        }
        *last = now;
        for c in typed.chars() {
            // A leading space means nothing (names don't start with one).
            if !(buffer.is_empty() && c.is_whitespace()) && !c.is_control() {
                buffer.push(c);
            }
        }
        if buffer.is_empty() {
            return;
        }
        let names: Vec<&str> = entry_list.iter().map(|e| e.name.as_str()).collect();
        let cursor = self
            .cursor
            .as_deref()
            .and_then(|c| names.iter().position(|n| *n == c));
        if let Some(index) = jump_target(&names, cursor, buffer) {
            let name = names[index].to_string();
            self.select_only(&name);
            self.pending_rename = None;
            self.scroll_to = Some(name);
            self.show_focus = true;
            ctx.request_repaint();
        }
    }

    /// Selected entries in display order.
    fn selected_entries<'a>(&self, all: &'a [Entry]) -> Vec<&'a Entry> {
        all.iter().filter(|e| self.is_selected(&e.name)).collect()
    }

    /// Delete / "Delete" menu item: ask first (the `entry_delete_dialog` window).
    fn ask_delete_entries(&mut self, tab_id: &str, targets: &[&Entry]) {
        self.entry_delete = Some(EntryDelete {
            tab_id: tab_id.to_string(),
            names: targets.iter().map(|e| e.name.clone()).collect(),
        });
    }

    /// Entry delete confirmation window. Files go to the Recycle Bin, but
    /// Ctrl+Z won't restore them (and the launch count is lost), so we
    /// warn. Enter = Delete, Esc / click outside = Cancel.
    fn entry_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.entry_delete else {
            return;
        };
        let tab_id = pending.tab_id.clone();
        let Some(tab) = self.config.tabs.iter().find(|t| t.id == tab_id).cloned() else {
            self.entry_delete = None;
            return;
        };
        // Current list: an entry may have vanished from outside meanwhile.
        let targets: Vec<Entry> = entries::list(&tab)
            .into_iter()
            .filter(|e| pending.names.contains(&e.name))
            .collect();
        if targets.is_empty() {
            self.entry_delete = None;
            return;
        }

        let modal = egui::Modal::new(egui::Id::unique("cratel-delete-entries")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.heading(match targets.as_slice() {
                [only] => format!("Delete \"{}\"?", only.name),
                many => format!("Delete {} items?", many.len()),
            });
            ui.add_space(4.0);
            ui.label(if targets.len() == 1 {
                "It will be moved to the Recycle Bin. This can't be undone \
                 with Ctrl+Z: you can restore it from the Recycle Bin, but \
                 its launch count will be lost."
            } else {
                "They will be moved to the Recycle Bin. This can't be undone \
                 with Ctrl+Z: you can restore them from the Recycle Bin, but \
                 their launch counts will be lost."
            });
            ui.add_space(8.0);
            let enter = ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() || enter {
                    return Some(true);
                }
                if ui.button("Cancel").clicked() {
                    return Some(false);
                }
                None
            })
            .inner
        });

        match modal.inner {
            Some(true) => {
                for entry in &targets {
                    let _ = entries::delete(&tab_id, entry);
                }
                self.clear_selection();
                self.entry_delete = None;
            }
            Some(false) => self.entry_delete = None,
            None if modal.should_close() => self.entry_delete = None,
            None => {}
        }
    }

    /// Entry menu. As in Explorer: if the clicked entry is part of the
    /// selection, Open/Copy path/Delete act on the whole selection;
    /// single-file actions are greyed out then.
    fn entry_context_menu(
        &mut self,
        ui: &mut egui::Ui,
        tab_id: &str,
        entry: &Entry,
        all: &[Entry],
    ) {
        let targets = if self.is_selected(&entry.name) {
            self.selected_entries(all)
        } else {
            vec![entry]
        };
        let single = targets.len() <= 1;
        const ONE_ITEM: &str = "Works on one item at a time";
        if ui.button("Open").clicked() {
            for t in &targets {
                self.open_entry(tab_id, t);
            }
            ui.close();
        }
        // As in Explorer: for a shortcut, the folder of the program it
        // points to. Checked only while the menu is open, for one entry.
        let location = if single {
            file_location(entry)
        } else {
            Some(Err(ONE_ITEM))
        };
        if let Some(location) = location {
            let reason = location.as_ref().err().copied().unwrap_or_default();
            let item = ui
                .add_enabled(location.is_ok(), egui::Button::new("Open file location"))
                .on_disabled_hover_text(reason);
            if let (true, Ok(path)) = (item.clicked(), &location) {
                platform::current::show_in_folder(path);
                ui.close();
            }
        }
        // Not for web links: a browser run as administrator makes no sense.
        if entry.is_shortcut
            && !entries::is_url_file(&entry.path)
            && ui
                .add_enabled(single, egui::Button::new("Run as administrator"))
                .on_disabled_hover_text(ONE_ITEM)
                .clicked()
        {
            platform::current::run_as_admin(&entry.path);
            entries::record_use(tab_id, &entry.name);
            ui.close();
        }
        let cut = ui
            .add(egui::Button::new("Cut").shortcut_text("Ctrl+X"))
            .clicked();
        let copy = ui
            .add(egui::Button::new("Copy").shortcut_text("Ctrl+C"))
            .clicked();
        if cut || copy {
            let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
            self.put_on_clipboard(ui.ctx(), paths, cut);
            ui.close();
        }
        if ui
            .button("Copy path")
            .on_hover_text(
                "Where the item points: the program's path or the web address, one line per item",
            )
            .clicked()
        {
            let paths: Vec<String> = targets
                .iter()
                .map(|t| entries::path_to_copy(&t.path))
                .collect();
            ui.ctx().copy_text(paths.join("\r\n"));
            ui.close();
        }
        ui.separator();
        if ui
            .add_enabled(single, egui::Button::new("Rename").shortcut_text("F2"))
            .on_disabled_hover_text(ONE_ITEM)
            .clicked()
        {
            self.start_rename(&entry.name);
            ui.close();
        }
        if ui
            .add(egui::Button::new("Delete").shortcut_text("Del"))
            .on_hover_text("Moves to the Recycle Bin")
            .clicked()
        {
            self.ask_delete_entries(tab_id, &targets);
            ui.close();
        }
        ui.separator();
        if ui
            .add_enabled(single, egui::Button::new("Properties"))
            .on_disabled_hover_text(ONE_ITEM)
            .clicked()
        {
            platform::current::show_properties(&entry.path);
            ui.close();
        }
    }

    fn start_rename(&mut self, name: &str) {
        self.pending_rename = None;
        self.select_only(name);
        self.renaming = Some(Renaming {
            entry_name: name.to_string(),
            buffer: name.to_string(),
            focus_requested: false,
        });
    }

    /// Name edit field drawn in place of the entry label. As in Explorer:
    /// Enter or a click anywhere else confirms, Escape cancels.
    fn rename_field(
        &mut self,
        ui: &mut egui::Ui,
        tab_id: &str,
        entry: &Entry,
        list_view: bool,
        cell_width: f32,
    ) {
        let Some(renaming) = self.renaming.as_mut() else {
            return;
        };
        let mut output = if list_view {
            egui::TextEdit::singleline(&mut renaming.buffer)
                .desired_width(ui.available_width().min(320.0))
                .show(ui)
        } else {
            // Icon view: as in Explorer, the field wraps text and grows downward,
            // drawn as an overlay above the grid (so it doesn't push rows apart
            // or hide under tiles drawn later).
            // A bit wider than the tile (as in Explorer): the field's frame and
            // margins eat space, and without this words would break mid-word.
            let width = cell_width + 20.0;
            let pos = pos2(ui.max_rect().center().x - width / 2.0, ui.cursor().min.y);
            let buffer = &mut renaming.buffer;
            egui::Area::new(egui::Id::unique(("cratel-rename", &entry.path)))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(ui.ctx(), |ui| {
                    egui::TextEdit::multiline(buffer)
                        .desired_width(width)
                        .desired_rows(1)
                        // Enter doesn't insert a newline; it confirms (below).
                        .return_key(None)
                        .align(egui::Align2::CENTER_TOP)
                        .show(ui)
                })
                .inner
        };
        // A file name can't contain newlines (e.g. from a paste).
        if renaming.buffer.contains(['\n', '\r']) {
            renaming.buffer.retain(|c| c != '\n' && c != '\r');
        }

        if !renaming.focus_requested {
            // Edit start: focus + select the whole name, so a new one can be
            // typed right away (like F2 in Explorer).
            output.response.request_focus();
            let all = egui::text::CCursorRange::select_all(&output.galley);
            output.state.cursor.set_char_range(Some(all));
            output.state.store(ui.ctx(), output.response.id);
            renaming.focus_requested = true;
            return;
        }

        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if escape {
            self.renaming = None;
        } else if enter || output.response.lost_focus() {
            if let Some(r) = self.renaming.take() {
                let trimmed = r.buffer.trim();
                if !trimmed.is_empty() && trimmed != r.entry_name {
                    match entries::rename(tab_id, &entry.name, &entry.path, trimmed) {
                        Ok(new_path) => {
                            self.select_only(trimmed);
                            self.push_undo(UndoStep::Rename {
                                tab_id: tab_id.to_string(),
                                old_name: entry.name.clone(),
                                new_name: trimmed.to_string(),
                                new_path,
                            });
                        }
                        Err(err) => {
                            let until = ui.input(|i| i.time) + 5.0;
                            self.status = Some((format!("Couldn't rename: {err}"), until));
                        }
                    }
                }
            }
        }
    }

    /// Handles the keyboard and a scheduled rename at the start of the frame
    /// (before entries are drawn). Returns the pressed movement key (and
    /// whether with Shift); `apply_nav` performs it once entries are laid out,
    /// since up/down movement depends on their position in the grid.
    fn handle_selection_keys(
        &mut self,
        ctx: &egui::Context,
        tab_id: &str,
        entry_list: &[Entry],
    ) -> Option<(Nav, NavMode)> {
        if let Some((name, deadline)) = &self.pending_rename {
            let now = ctx.input(|i| i.time);
            if now >= *deadline {
                let name = name.clone();
                if self.selected == [name.as_str()] {
                    self.start_rename(&name);
                } else {
                    self.pending_rename = None;
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(deadline - now));
            }
        }

        // Entries that no longer exist (deleted, moved from outside).
        self.selected
            .retain(|n| entry_list.iter().any(|e| &e.name == n));
        // Keys then belong to the edit field / dialog (Delete in the tab
        // name field must not delete the selected entries).
        if self.renaming.is_some()
            || self.tab_renaming.is_some()
            || self.tab_delete.is_some()
            || self.entry_delete.is_some()
            || self.hotkey_capture
            || self.popup_open
            // Not `egui_wants_keyboard_input`: that's true with focus on any
            // widget, including a clicked entry.
            || ctx.text_edit_focused()
        {
            return None;
        }
        let (select_all, toggle, f2, enter, delete, escape, menu, nav, typed) = ctx.input(|i| {
            // Modifiers come from the key event itself, not the current state
            // (`i.modifiers` is the state at the end of the frame; a quick
            // Ctrl+arrow can fit in one frame together with releasing Ctrl
            // and would look like a plain arrow).
            let pressed = |key: egui::Key| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Key {
                        key: k,
                        pressed: true,
                        modifiers,
                        ..
                    } if *k == key => Some(*modifiers),
                    _ => None,
                })
            };
            // Shift extends the selection, Ctrl alone moves only the cursor
            // (Ctrl+Shift: like Shift); with Alt movement keys do nothing.
            let mode = |m: egui::Modifiers| match (m.shift, m.command) {
                (true, _) => NavMode::Extend,
                (false, true) => NavMode::MoveCursor,
                (false, false) => NavMode::Select,
            };
            let nav = [
                (egui::Key::ArrowLeft, Nav::Left),
                (egui::Key::ArrowRight, Nav::Right),
                (egui::Key::ArrowUp, Nav::Up),
                (egui::Key::ArrowDown, Nav::Down),
                (egui::Key::PageUp, Nav::PageUp),
                (egui::Key::PageDown, Nav::PageDown),
                (egui::Key::Home, Nav::Home),
                (egui::Key::End, Nav::End),
            ]
            .into_iter()
            .find_map(|(key, nav)| pressed(key).filter(|m| !m.alt).map(|m| (nav, mode(m))));
            // Context menu from the keyboard: Shift+F10 or the Menu key.
            let menu = pressed(egui::Key::F10).is_some_and(|m| m.shift_only())
                || pressed(egui::Key::Menu).is_some_and(|m| m.is_none());
            // Letters for jump-by-name. egui doesn't report ones typed with
            // Ctrl as text (they're shortcuts), but does report AltGr (e.g. "é"
            // from AltGr+E on the US-International layout).
            let typed: String = i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            (
                pressed(egui::Key::A).is_some_and(|m| m.command),
                pressed(egui::Key::Space).is_some_and(|m| m.command && !m.alt),
                i.key_pressed(egui::Key::F2),
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Delete),
                i.key_pressed(egui::Key::Escape),
                menu,
                nav,
                typed,
            )
        });
        let targets = self.selected_entries(entry_list);
        if select_all {
            self.selected = entry_list.iter().map(|e| e.name.clone()).collect();
        } else if toggle {
            // Ctrl+Space: add/remove the entry under the cursor (like
            // Ctrl+click), the rest of the selection stays. The cursor stays
            // put and just becomes the new anchor for Shift.
            let cursor = self
                .cursor
                .clone()
                .filter(|c| entry_list.iter().any(|e| &e.name == c));
            if let Some(name) = cursor {
                if self.is_selected(&name) {
                    self.selected.retain(|n| n != &name);
                } else {
                    self.selected.push(name.clone());
                }
                self.anchor = Some(name);
                self.pending_rename = None;
                self.show_focus = true;
            }
        } else if menu {
            // Menu for the selection, at the entry under the cursor (if it's
            // selected), otherwise at the first selected one; with no
            // selection, the empty-space menu (View / Sort by).
            let target = self
                .cursor
                .clone()
                .filter(|c| self.is_selected(c))
                .or_else(|| targets.first().map(|e| e.name.clone()));
            self.scroll_to.clone_from(&target);
            self.keyboard_menu = Some(KeyboardMenu {
                target,
                opened: false,
            });
            // The empty-space menu is drawn before the entries; it opens
            // in the next frame.
            ctx.request_repaint();
        } else if f2 {
            if let [only] = targets.as_slice() {
                self.start_rename(&only.name);
            }
        } else if enter {
            for t in &targets {
                self.open_entry(tab_id, t);
            }
        } else if delete && !targets.is_empty() {
            self.ask_delete_entries(tab_id, &targets);
        } else if escape {
            self.clear_selection();
        } else if nav.is_some() {
            return nav;
        } else if !typed.is_empty() {
            self.type_to_jump(ctx, &typed, entry_list);
        }
        None
    }

    /// Context menu for empty space in the tab panel, as in Explorer:
    /// "View" and "Sort by" submenus.
    fn tab_settings_menu(ui: &mut egui::Ui, tab: &mut Tab) {
        ui.menu_button("View", |ui| {
            ui.radio_value(&mut tab.view, ViewMode::Icon, "Icons");
            // Icon size grouped with "Icons": indented under it, aligned with
            // the radio item's text, no label (description in the tooltip).
            // Even sizes only (step 2): an icon with an even side centers in
            // the tile exactly on the pixel grid. "Smart aim" would snap the
            // dragged value to round numbers (e.g. 46 → 50), so it's off; the
            // slider is 2 px per step wide, i.e. every size in turn at ~104 px
            // length. Above the slider, preset size buttons; the one matching
            // the current size is highlighted (none for an off-list size). In
            // list view the size changes nothing (LIST_ICON_SIZE), so the
            // buttons and slider are greyed out then.
            let indent = {
                let spacing = ui.spacing();
                spacing.icon_width + spacing.icon_spacing - spacing.item_spacing.x
            };
            ui.add_enabled_ui(tab.view == ViewMode::Icon, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    for (size, label) in ICON_SIZE_PRESETS {
                        ui.selectable_value(&mut tab.icon_size, size, label)
                            .on_hover_text(format!("{size} px"));
                    }
                });
                ui.horizontal(|ui| {
                    ui.add_space(indent);
                    ui.spacing_mut().slider_width = (ICON_SIZE_MAX - ICON_SIZE_MIN) as f32;
                    ui.add(
                        egui::Slider::new(&mut tab.icon_size, ICON_SIZE_MIN..=ICON_SIZE_MAX)
                            .smart_aim(false)
                            .step_by(2.0),
                    )
                    .on_hover_text("Icon size");
                });
            });
            ui.radio_value(&mut tab.view, ViewMode::List, "List");
        });
        ui.menu_button("Sort by", |ui| {
            ui.radio_value(&mut tab.sort, SortMode::Name, "Name");
            ui.radio_value(&mut tab.sort, SortMode::Added, "Date added")
                .on_hover_text("Newest first");
            ui.radio_value(&mut tab.sort, SortMode::Usage, "Most used")
                .on_hover_text("By how many times each item was opened from CrateL");
            ui.radio_value(
                &mut tab.sort,
                SortMode::Manual,
                "Custom order (drag to arrange)",
            );
        });
    }

    /// Tab bar: switching, dragging (reorder), double-click or menu → rename,
    /// menu → delete, "+" → new tab.
    ///
    /// Tabs sit in a horizontal scroll area clipped to the free space (they
    /// don't go under the search field and ☰). When they don't fit:
    /// [‹][tabs][›][⌄][+]; otherwise "+" sits right after the last tab.
    fn tab_bar(&mut self, ui: &mut egui::Ui) {
        let mut move_tab: Option<(usize, usize)> = None;
        let mut entry_drag_over_tab: Option<usize> = None;
        // Files from Explorer over a tab name (by the previous frame's rects;
        // egui doesn't track the pointer then).
        let files_dragged = files_hovered(ui.ctx());
        let files_over_tab = if files_dragged {
            self.tab_under_cursor(ui.ctx())
        } else {
            None
        };
        let dragging = files_dragged || egui::DragAndDrop::has_any_payload(ui.ctx());
        self.tab_rects.clear();

        let spacing = ui.spacing().item_spacing.x;
        let avail = ui.available_width();
        let strip = &self.tab_strip;
        let overflow = strip.content > avail - strip.plus_width - spacing + 0.5;
        let mut tabs = |app: &mut Self, ui: &mut egui::Ui, max_width: f32| {
            app.tab_scroll_area(
                ui,
                max_width,
                &files_over_tab,
                &mut move_tab,
                &mut entry_drag_over_tab,
            );
        };
        if overflow {
            // In a narrow window ‹ › go first: ⌄ is enough to reach every
            // tab, and it leaves more room for the tabs themselves.
            const MIN_STRIP_WITH_ARROWS: f32 = 90.0;
            let button = ui.spacing().interact_size.y * 0.9 + spacing;
            let arrows =
                avail - self.tab_strip.plus_width - spacing - 3.0 * button >= MIN_STRIP_WITH_ARROWS;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.plus_button(ui);
                self.all_tabs_button(ui);
                if arrows {
                    self.strip_arrow(ui, true, dragging);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if arrows {
                        self.strip_arrow(ui, false, dragging);
                    }
                    tabs(self, ui, ui.available_width());
                });
            });
        } else {
            tabs(self, ui, avail - self.tab_strip.plus_width - spacing);
            self.plus_button(ui);
        }
        // Tab to reveal (e.g. clicked, partly hidden); it scrolls into view
        // in the next frame.
        if self.tab_strip.revealed.is_none() {
            ui.ctx().request_repaint();
        }

        if entry_drag_over_tab.is_none() {
            self.drag_hover_tab = None;
        }
        if let Some((from, to)) = move_tab {
            self.move_tab(from, to);
        }
    }

    /// Tabs in a horizontal scroll area (no scroll bar; the mouse wheel
    /// scrolls horizontally).
    fn tab_scroll_area(
        &mut self,
        ui: &mut egui::Ui,
        max_width: f32,
        files_over_tab: &Option<String>,
        move_tab: &mut Option<(usize, usize)>,
        entry_drag_over_tab: &mut Option<usize>,
    ) {
        let area = egui::ScrollArea::horizontal()
            .id_salt("cratel-tab-strip")
            .max_width(max_width.max(0.0))
            // By default egui doesn't shrink the area below 64 pt; in a narrow
            // window the tabs would then go under the search field and ☰.
            .min_scrolled_width(0.0)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
        // We keep the offset ourselves: the area id depends on the parent
        // layout, which changes when the arrows appear (different egui state).
        let offset = self
            .tab_strip
            .scroll_to
            .take()
            .unwrap_or(self.tab_strip.offset);
        let area = area.horizontal_scroll_offset(offset);
        ui.scope(|ui| {
            ui.style_mut().always_scroll_the_only_direction = true;
            let out = area.show(ui, |ui| {
                ui.horizontal(|ui| {
                    self.tab_buttons(ui, files_over_tab, move_tab, entry_drag_over_tab)
                })
                .inner
            });
            let left = out.inner_rect.left();
            let offset = out.state.clamped_offset().x;
            // Where the content is actually drawn (differs from `offset` during
            // edge "rubber-banding").
            let drawn = out.state.unclamped_offset().x;
            let width = out.inner_rect.width();
            let content = out.content_size.x;
            let strip = &mut self.tab_strip;
            // A width change (new/deleted tab, name, window size) may change
            // the bar layout; recompute it next frame and reveal the current
            // tab again.
            if (strip.content - content).abs() > 0.5 || (strip.width - width).abs() > 0.5 {
                strip.revealed = None;
                ui.ctx().request_repaint();
            }
            strip.offset = offset;
            strip.width = width;
            strip.content = content;
            strip.spans = out
                .inner
                .iter()
                .map(|r| (r.left() - left + drawn, r.right() - left + drawn))
                .collect();
        });
    }

    fn plus_button(&mut self, ui: &mut egui::Ui) {
        let resp = ui.button("+").on_hover_text("New tab (Ctrl+T)");
        self.tab_strip.plus_width = resp.rect.width();
        if resp.clicked() {
            self.new_tab();
        }
    }

    /// Status bar at the bottom of the window, shown only while there is a
    /// message (e.g. "Couldn't undo", a settings file problem at startup).
    /// Full width and wrapped, so a long message is readable however many
    /// tabs there are.
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let now = ui.input(|i| i.time);
        if self.status.as_ref().is_some_and(|(_, until)| now >= *until) {
            self.status = None;
        }
        let Some((message, until)) = self.status.clone() else {
            return;
        };
        egui::Panel::bottom("status").show(ui, |ui| {
            let color = ui.visuals().warn_fg_color;
            ui.add(egui::Label::new(egui::RichText::new(message).color(color)).wrap());
        });
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(until - now));
    }

    /// ‹ / › arrow on a clipped bar: a click reveals the next hidden tab; a
    /// dragged entry/file/tab held over the arrow scrolls the bar smoothly
    /// (so it can be dropped on a hidden tab).
    fn strip_arrow(&mut self, ui: &mut egui::Ui, forward: bool, dragging: bool) {
        let s = &self.tab_strip;
        let max_offset = (s.content - s.width).max(0.0);
        let enabled = if forward {
            s.offset < max_offset - 0.5
        } else {
            s.offset > 0.5
        };
        let (dir, hint) = if forward {
            (Chevron::Right, "Scroll tabs right")
        } else {
            (Chevron::Left, "Scroll tabs left")
        };
        let resp = chevron_button(ui, dir, enabled).on_hover_text(hint);
        if resp.clicked() {
            self.tab_strip.scroll_to = Some(strip_step(&s.spans, s.offset, s.width, forward));
            ui.ctx().request_repaint();
        }
        let ctx = ui.ctx();
        let over = cursor_pos(ctx)
            .or_else(|| ctx.pointer_hover_pos())
            .is_some_and(|p| resp.rect.contains(p));
        if enabled && dragging && over {
            const SPEED: f32 = 400.0; // pt/s
            let dt = ui.input(|i| i.stable_dt).min(0.1);
            let delta = if forward { SPEED * dt } else { -SPEED * dt };
            let s = &self.tab_strip;
            self.tab_strip.scroll_to = Some((s.offset + delta).clamp(0.0, max_offset));
            ctx.request_repaint();
        }
    }

    /// ⌄: list of all tabs (current one marked) when they don't fit in the
    /// bar.
    fn all_tabs_button(&mut self, ui: &mut egui::Ui) {
        let resp = chevron_button(ui, Chevron::Down, true).on_hover_text("All tabs");
        let opening = resp.clicked();
        // Width from the longest name (+ room for the scroll bar), height
        // down to the window bottom; the list must not leave the window.
        let font = egui::TextStyle::Button.resolve(ui.style());
        let widest = self
            .config
            .tabs
            .iter()
            .map(|t| {
                ui.painter()
                    .layout_no_wrap(t.name.clone(), font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            })
            .fold(0.0, f32::max);
        let width = widest + 2.0 * ui.spacing().button_padding.x + 16.0;
        let max_height = (ui.ctx().content_rect().bottom() - resp.rect.bottom() - 24.0).max(60.0);
        egui::Popup::menu(&resp)
            .align(egui::RectAlign::BOTTOM_END)
            .width(width)
            .show(|ui| {
                egui::ScrollArea::vertical()
                    .max_height(max_height)
                    .show(ui, |ui| {
                        for i in 0..self.config.tabs.len() {
                            let name = self.config.tabs[i].name.clone();
                            let item = ui.selectable_label(i == self.current_tab, name);
                            if opening && i == self.current_tab {
                                item.scroll_to_me(Some(egui::Align::Center));
                            }
                            if item.clicked() {
                                self.switch_tab(i);
                                ui.close();
                            }
                        }
                    });
            });
    }

    /// Tab buttons (inside the scroll strip). Returns their rects.
    fn tab_buttons(
        &mut self,
        ui: &mut egui::Ui,
        files_over_tab: &Option<String>,
        move_tab: &mut Option<(usize, usize)>,
        entry_drag_over_tab: &mut Option<usize>,
    ) -> Vec<egui::Rect> {
        let tab_count = self.config.tabs.len();
        let mut rects = Vec::with_capacity(tab_count);
        for i in 0..tab_count {
            let tab_id = self.config.tabs[i].id.clone();
            if self
                .tab_renaming
                .as_ref()
                .is_some_and(|r| r.tab_id == tab_id)
            {
                // The field keeps itself visible (see `tab_rename_field`).
                if i == self.current_tab {
                    self.tab_strip.revealed = Some(tab_id.clone());
                }
                rects.push(self.tab_rename_field(ui, i));
                continue;
            }

            let name = self.config.tabs[i].name.clone();
            let resp = ui
                .selectable_label(i == self.current_tab, &name)
                .interact(egui::Sense::drag());
            resp.dnd_set_drag_payload(TabDrag(i));
            rects.push(resp.rect);
            // Only the visible part: a hidden tab doesn't catch dropped files.
            let visible = resp.rect.intersect(ui.clip_rect());
            if visible.is_positive() {
                self.tab_rects.push((tab_id.clone(), visible));
            }
            if i == self.current_tab && self.tab_strip.revealed.as_ref() != Some(&tab_id) {
                resp.scroll_to_me(None);
                self.tab_strip.revealed = Some(tab_id.clone());
            }

            // Files from outside over a tab: a drop adds them to it, and
            // hovering opens it (as when dragging entries).
            if files_over_tab.as_ref() == Some(&tab_id) {
                *entry_drag_over_tab = Some(i);
                if i != self.current_tab {
                    self.hover_open_tab(ui.ctx(), i);
                }
                ui.painter().rect_stroke(
                    resp.rect.expand(1.0),
                    4.0,
                    egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                    egui::StrokeKind::Outside,
                );
            }

            if let Some(from) = resp.dnd_hover_payload::<TabDrag>() {
                if from.0 != i {
                    // Insertion marker: on the side where the dragged tab
                    // will land after the drop.
                    let x = if from.0 < i {
                        resp.rect.right() + 2.0
                    } else {
                        resp.rect.left() - 2.0
                    };
                    ui.painter().vline(
                        x,
                        resp.rect.y_range(),
                        egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                    );
                }
            }
            if let Some(from) = release_payload::<TabDrag>(&resp) {
                if from.0 != i {
                    *move_tab = Some((from.0, i));
                }
            }

            // Entry dragged over a tab: hovering opens it (as in Explorer),
            // and a drop on a tab other than the source moves the file there
            // (with Ctrl: copies).
            if let Some(drag) = resp.dnd_hover_payload::<EntryDrag>() {
                *entry_drag_over_tab = Some(i);
                if i != self.current_tab {
                    self.hover_open_tab(ui.ctx(), i);
                }
                if drag.tab_id != tab_id {
                    ui.painter().rect_stroke(
                        resp.rect.expand(1.0),
                        4.0,
                        egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                        egui::StrokeKind::Outside,
                    );
                    show_copy_cursor(ui.ctx());
                }
            }
            if let Some(moved) = release_payload_if::<EntryDrag>(&resp, |d| d.tab_id != tab_id) {
                self.drop_entry_into_tab(ui.ctx(), &moved, &tab_id);
            }

            if resp.double_clicked() {
                self.start_tab_rename(i);
            } else if resp.clicked() {
                self.switch_tab(i);
            }
            sticky_context_menu(&resp, None, |ui| {
                if ui
                    .button("Rename")
                    .on_hover_text("Or double-click the tab")
                    .clicked()
                {
                    self.start_tab_rename(i);
                    ui.close();
                }
                let can_delete = tab_count > 1;
                let delete = ui
                    .add_enabled(can_delete, egui::Button::new("Delete…"))
                    .on_hover_text("Moves the tab's folder, with its shortcuts, to the Recycle Bin")
                    .on_disabled_hover_text("The last tab can't be deleted");
                if delete.clicked() {
                    self.tab_delete = Some(TabDelete {
                        tab_id: tab_id.clone(),
                        error: None,
                    });
                    ui.close();
                }
                ui.separator();
                ui.menu_button("Settings", |ui| {
                    if let Some(tab) = self.config.tabs.get_mut(i) {
                        Self::tab_settings_menu(ui, tab);
                    }
                });
            });
        }
        rects
    }

    /// App menu (☰ at the right end of the tab bar): settings and actions for
    /// the whole app, not a single tab.
    fn app_menu(&mut self, ui: &mut egui::Ui) {
        // Settings (theme, shortcut field, checkbox) don't close the menu on
        // click; otherwise the text field would vanish when typing into it.
        // Actions (Open data folder) close it themselves via `ui.close()`.
        let config = egui::containers::menu::MenuConfig::new()
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
        let (response, inner) = egui::containers::menu::MenuButton::new("☰")
            .config(config)
            .ui(ui, |ui| {
                if ui
                    .button("Open data folder")
                    .on_hover_text(
                        "Settings and the tabs: each tab is a folder of shortcuts under \"tabs\"",
                    )
                    .clicked()
                {
                    if let Some(dir) = config::data_dir() {
                        platform::current::open_path(&dir);
                    }
                    ui.close();
                }
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Theme");
                    let mut theme = self.config.ui.theme;
                    ui.selectable_value(&mut theme, Theme::Light, "Light");
                    ui.selectable_value(&mut theme, Theme::Dark, "Dark");
                    ui.selectable_value(&mut theme, Theme::System, "System")
                        .on_hover_text("Follows the system's light or dark mode");
                    if theme != self.config.ui.theme {
                        self.config.ui.theme = theme;
                        apply_theme(ui.ctx(), theme);
                        let _ = self.save_config();
                    }
                });
                // Segoe UI is a Windows font; elsewhere there's no choice.
                if cfg!(target_os = "windows") {
                    ui.horizontal(|ui| {
                        ui.label("Font");
                        let mut font = self.config.ui.font;
                        ui.selectable_value(&mut font, UiFont::Default, "Default")
                            .on_hover_text("CrateL's built-in font");
                        ui.selectable_value(&mut font, UiFont::SegoeUi, "Segoe UI");
                        if font != self.config.ui.font {
                            self.config.ui.font = font;
                            apply_font(ui.ctx(), font);
                            let _ = self.save_config();
                        }
                    });
                }
                // Appearance (theme, font, icons) together; tray separately.
                self.icon_mode_setting(ui);
                self.icon_cache_setting(ui);
                if self.tray_ready {
                    ui.separator();
                    self.tray_settings(ui);
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::Close);
                }
                ui.separator();
                ui.weak(concat!("CrateL v", env!("CARGO_PKG_VERSION")));
            });
        // Menu closed during recording (Esc, click outside): cancel.
        if inner.is_none() && self.hotkey_capture {
            self.finish_hotkey_capture(None, ui.input(|i| i.time));
        }
        response.on_hover_text("Settings");
    }

    /// "Icons" in the ☰ menu: Sharp (icon at the exact size from Windows) or
    /// Smooth (large, downscaled by us; softer, as in DeskL).
    fn icon_mode_setting(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Icons");
            let mut mode = self.config.ui.icon_mode;
            ui.selectable_value(&mut mode, IconMode::Sharp, "Sharp")
                .on_hover_text(
                    "Each icon at its exact size, as drawn for that size: crisp, like Explorer",
                );
            ui.selectable_value(&mut mode, IconMode::Smooth, "Smooth")
                .on_hover_text("Icons scaled down from their largest version: softer");
            if mode != self.config.ui.icon_mode {
                self.config.ui.icon_mode = mode;
                self.reset_icons();
                let _ = self.save_config();
            }
        });
    }

    /// "Cache icons" in the ☰ menu: icons from the on-disk cache appear at once.
    fn icon_cache_setting(&mut self, ui: &mut egui::Ui) {
        if ui
            .checkbox(&mut self.config.ui.icon_cache, "Cache icons")
            .on_hover_text(
                "Keep a copy of each icon on disk so tabs show their icons instantly at start. \
                 Turning this off deletes the copies.",
            )
            .changed()
        {
            let shown = self
                .icons
                .iter()
                .filter_map(|(path, slot)| {
                    let texture = slot.texture.as_ref()?;
                    Some(IconRequest {
                        path: path.clone(),
                        px: texture.made_for,
                        mode: self.config.ui.icon_mode,
                        generation: self.icon_generation,
                    })
                })
                .collect();
            self.icon_loader.set_cache(self.config.ui.icon_cache, shown);
            let _ = self.save_config();
        }
    }

    /// Tray settings in the ☰ menu: "Minimize to tray" and the global shortcut.
    fn tray_settings(&mut self, ui: &mut egui::Ui) {
        if ui
            .checkbox(&mut self.config.ui.minimize_to_tray, "Minimize to tray")
            .on_hover_text("The minimize button hides CrateL to a tray icon instead of the taskbar")
            .changed()
        {
            platform::current::tray::set_minimize_to_tray(self.config.ui.minimize_to_tray);
            let _ = self.save_config();
        }
        ui.horizontal(|ui| {
            ui.label("Shortcut");
            let label = if self.hotkey_capture {
                "Press keys…"
            } else if self.config.ui.hotkey.is_empty() {
                "none"
            } else {
                &self.config.ui.hotkey
            };
            let hint = if self.hotkey_capture {
                "Press the new shortcut with Ctrl, Alt, Shift or Win. Esc cancels, Backspace removes the shortcut."
            } else if self.hotkey_ok {
                "Shows or hides CrateL from any app. Click to record a new one."
            } else {
                "Not active: used by another app. Click to record a new one."
            };
            // The menu style makes buttons transparent; this one should look
            // like a clickable field (background and border like a text field).
            let mut button = egui::Button::new(label)
                .selected(self.hotkey_capture)
                .min_size(vec2(120.0, 0.0));
            if !self.hotkey_capture {
                let visuals = ui.visuals();
                button = button
                    .fill(visuals.text_edit_bg_color())
                    .stroke(visuals.widgets.inactive.bg_stroke);
            }
            if ui.add(button).on_hover_text(hint).clicked() {
                if self.hotkey_capture {
                    self.finish_hotkey_capture(None, ui.input(|i| i.time));
                } else {
                    self.start_hotkey_capture();
                }
            }
        });
        if self.hotkey_capture {
            self.capture_hotkey_keys(ui);
        }
    }

    /// Reads keys pressed during recording and removes them from the input,
    /// so they don't also act on entries (Enter, Delete, Ctrl+A...).
    fn capture_hotkey_keys(&mut self, ui: &mut egui::Ui) {
        let win = platform::current::tray::win_key_down();
        let (now, pressed) = ui.input_mut(|i| {
            // Bare modifiers (egui reports them as separate keys) wait for
            // the actual key.
            let pressed = i.events.iter().rev().find_map(|event| match event {
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    let key = physical_key.unwrap_or(*key);
                    (!is_modifier_key(key)).then_some((key, *modifiers))
                }
                _ => None,
            });
            i.events
                .retain(|e| !matches!(e, egui::Event::Key { .. } | egui::Event::Text(_)));
            (i.time, pressed)
        });
        let Some((key, modifiers)) = pressed else {
            return;
        };
        let any_modifier = modifiers.ctrl || modifiers.alt || modifiers.shift || win;
        match key {
            egui::Key::Escape if !any_modifier => self.finish_hotkey_capture(None, now),
            egui::Key::Backspace | egui::Key::Delete if !any_modifier => {
                self.finish_hotkey_capture(Some(String::new()), now)
            }
            _ if !any_modifier => {
                self.status = Some((
                    format!("Add Ctrl, Alt, Shift or Win to {}", key.name()),
                    now + 4.0,
                ));
            }
            _ => {
                let name = hotkey_key_name(key);
                let mut parts = Vec::new();
                if win {
                    parts.push("Win");
                }
                if modifiers.ctrl {
                    parts.push("Ctrl");
                }
                if modifiers.alt {
                    parts.push("Alt");
                }
                if modifiers.shift {
                    parts.push("Shift");
                }
                parts.push(name);
                self.finish_hotkey_capture(Some(parts.join("+")), now);
            }
        }
    }

    /// Entry dragged over tab `index`: after a short hover it switches to
    /// that tab, so the entry can be dropped at a specific place.
    fn hover_open_tab(&mut self, ctx: &egui::Context, index: usize) {
        let now = ctx.input(|i| i.time);
        match self.drag_hover_tab {
            Some((hovered, since)) if hovered == index => {
                let elapsed = now - since;
                if elapsed >= TAB_HOVER_OPEN_DELAY {
                    self.drag_hover_tab = None;
                    self.switch_tab(index);
                    // The tab bar is already drawn this frame; repaint so the
                    // active tab highlight is right immediately.
                    ctx.request_repaint();
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                        TAB_HOVER_OPEN_DELAY - elapsed,
                    ));
                }
            }
            _ => {
                self.drag_hover_tab = Some((index, now));
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(TAB_HOVER_OPEN_DELAY));
            }
        }
    }

    /// Drop of an entry from another tab into `to_tab_id`: a move, or with
    /// Ctrl held, a copy (as in Explorer).
    fn drop_entry_into_tab(&mut self, ctx: &egui::Context, moved: &EntryDrag, to_tab_id: &str) {
        let copy = ctx.input(|i| i.modifiers.ctrl);
        let from_order = entries::manual_order(&moved.tab_id);
        let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (name, path) in &moved.items {
            if copy {
                if let Ok(dest) = entries::copy_to_tab(path, to_tab_id) {
                    done.push((path.clone(), dest));
                }
            } else if let Ok(dest) = entries::move_to_tab(&moved.tab_id, name, path, to_tab_id) {
                self.icons.remove(path);
                self.selected.retain(|n| n != name);
                done.push((path.clone(), dest));
            }
        }
        if done.is_empty() {
            return;
        }
        let step = if copy {
            UndoStep::Create {
                tab_id: to_tab_id.to_string(),
                paths: done.into_iter().map(|(_, dest)| dest).collect(),
                label: "Copy",
            }
        } else {
            UndoStep::Move {
                from_tab: moved.tab_id.clone(),
                to_tab: to_tab_id.to_string(),
                from_order,
                items: done,
            }
        };
        self.push_undo(step);
    }

    /// Window-wide shortcuts: tab switching (Ctrl+Tab / Ctrl+Shift+Tab,
    /// Ctrl+PageDown / Ctrl+PageUp: cyclic; Ctrl+1…8: n-th, Ctrl+9: last,
    /// as in browsers), new tab (Ctrl+T) and search (Ctrl+F). They also work
    /// with focus in the search field; not during a rename, a dialog or
    /// shortcut recording.
    fn window_keys(&mut self, ctx: &egui::Context) {
        if self.renaming.is_some()
            || self.tab_renaming.is_some()
            || self.tab_delete.is_some()
            || self.entry_delete.is_some()
            || self.hotkey_capture
        {
            return;
        }
        use egui::{Key, Modifiers};
        let ctrl_shift = Modifiers::COMMAND | Modifiers::SHIFT;
        const NUMBERS: [Key; 9] = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        // `consume_key(COMMAND, …)` also matches with Shift held, so the
        // Shift variant is checked first.
        let (prev, next, number, new_tab, find) = ctx.input_mut(|i| {
            let prev = i.consume_key(ctrl_shift, Key::Tab)
                || i.consume_key(Modifiers::COMMAND, Key::PageUp);
            let next = i.consume_key(Modifiers::COMMAND, Key::Tab)
                || i.consume_key(Modifiers::COMMAND, Key::PageDown);
            let number = NUMBERS
                .iter()
                .position(|&key| i.consume_key(Modifiers::COMMAND, key));
            (
                prev,
                next,
                number,
                i.consume_key(Modifiers::COMMAND, Key::T),
                i.consume_key(Modifiers::COMMAND, Key::F),
            )
        });
        let count = self.config.tabs.len();
        if count > 0 {
            if prev {
                self.switch_tab((self.current_tab + count - 1) % count);
            } else if next {
                self.switch_tab((self.current_tab + 1) % count);
            } else if let Some(n) = number {
                self.switch_tab(if n == 8 { count - 1 } else { n.min(count - 1) });
            }
        }
        if new_tab {
            self.new_tab();
        } else if find {
            self.search.get_or_insert_with(String::new);
            self.search_focus = true;
        }
    }

    /// Search field in the tab bar (on the right, before ☰), shown only
    /// after Ctrl+F. Filters the current tab's entries by name. Escape or ✕
    /// closes and clears it; Enter / Down arrow go to the results (select
    /// the first); an empty field hides on a click outside.
    fn search_field(&mut self, ui: &mut egui::Ui) {
        let Some(query) = self.search.as_mut() else {
            return;
        };
        let close = ui
            .small_button("✕")
            .on_hover_text("Close search (Esc)")
            .clicked();
        // A full 160 pt, less (down to 80) in a narrow window, to leave room
        // for the tabs, ⌄ and "+" (drawn later, on the left).
        const ROOM_FOR_TABS: f32 = 160.0;
        let width = (ui.available_width() - ROOM_FOR_TABS).clamp(80.0, 160.0);
        let mut output = egui::TextEdit::singleline(query)
            .hint_text("Search tab")
            .desired_width(width)
            .show(ui);
        output.response.response =
            output.response.response.clone().on_hover_text(
                "Filters this tab by name. Enter or Down arrow moves to the results.",
            );
        let empty = query.is_empty();
        if self.search_focus {
            self.search_focus = false;
            output.response.request_focus();
            let all = egui::text::CCursorRange::select_all(&output.galley);
            output.state.cursor.set_char_range(Some(all));
            output.state.store(ui.ctx(), output.response.id);
            return;
        }
        let response = output.response;
        // Keys handled here are consumed so the list (drawn later in the
        // same frame) doesn't get e.g. Enter, which would open the selected
        // entries.
        // Focus state is read before `input_mut`: `has_focus` locks the egui
        // context itself, so calling it inside would deadlock the app.
        let has_focus = response.has_focus();
        let focused = has_focus || response.lost_focus();
        let (escape, enter, down) = ui.input_mut(|i| {
            (
                focused && i.consume_key(egui::Modifiers::NONE, egui::Key::Escape),
                focused && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
                has_focus && i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            )
        });
        if close || escape {
            self.search = None;
            response.surrender_focus();
        } else if enter || down {
            response.surrender_focus();
            self.search_to_list = true;
        } else if response.lost_focus() && empty {
            self.search = None;
        }
    }

    fn switch_tab(&mut self, index: usize) {
        // Also for the current one: a clicked, partly hidden tab is revealed.
        self.tab_strip.revealed = None;
        if index != self.current_tab {
            self.current_tab = index;
            self.clear_selection();
            self.renaming = None;
        }
    }

    /// Moves tab `from` to position `to`, keeping the active tab.
    fn move_tab(&mut self, from: usize, to: usize) {
        let len = self.config.tabs.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let ids = self.config.tabs.iter().map(|t| t.id.clone()).collect();
        self.push_undo(UndoStep::TabOrder { ids });
        let tabs = &mut self.config.tabs;
        let current_id = tabs[self.current_tab].id.clone();
        let tab = tabs.remove(from);
        tabs.insert(to, tab);
        self.current_tab = tabs.iter().position(|t| t.id == current_id).unwrap_or(0);
        let _ = self.save_config();
    }

    fn start_tab_rename(&mut self, index: usize) {
        let Some(tab) = self.config.tabs.get(index) else {
            return;
        };
        self.tab_renaming = Some(TabRenaming {
            tab_id: tab.id.clone(),
            buffer: tab.name.clone(),
            focus_requested: false,
        });
        self.switch_tab(index);
    }

    /// Tab name edit field in the bar: Enter/click outside confirms, Escape
    /// cancels (same as for entries).
    /// Returns the field rect (the tab's place in the bar).
    fn tab_rename_field(&mut self, ui: &mut egui::Ui, index: usize) -> egui::Rect {
        let Some(renaming) = self.tab_renaming.as_mut() else {
            return egui::Rect::NOTHING;
        };
        let font = egui::TextStyle::Button.resolve(ui.style());
        let text_width = ui
            .painter()
            .layout_no_wrap(renaming.buffer.clone(), font, egui::Color32::WHITE)
            .size()
            .x;
        // `min_size`: in the scroll strip TextEdit shrinks to the space left
        // in view (even to 24 pt); the field should have its full width.
        let width = (text_width + 16.0).max(80.0);
        let mut output = egui::TextEdit::singleline(&mut renaming.buffer)
            .desired_width(width)
            .min_size(egui::vec2(width, 0.0))
            .show(ui);
        let rect = output.response.rect;
        // The field grows while typing; keep it in view in the tab bar.
        output.response.scroll_to_me(None);

        if !renaming.focus_requested {
            output.response.request_focus();
            let all = egui::text::CCursorRange::select_all(&output.galley);
            output.state.cursor.set_char_range(Some(all));
            output.state.store(ui.ctx(), output.response.id);
            renaming.focus_requested = true;
            return rect;
        }

        let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
        let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
        if escape {
            self.tab_renaming = None;
        } else if enter || output.response.lost_focus() {
            if let Some(r) = self.tab_renaming.take() {
                let trimmed = r.buffer.trim();
                if let Some(tab) = self.config.tabs.get_mut(index) {
                    if !trimmed.is_empty() && trimmed != tab.name {
                        let old_name = std::mem::replace(&mut tab.name, trimmed.to_string());
                        let tab_id = tab.id.clone();
                        let _ = self.save_config();
                        self.push_undo(UndoStep::TabRename { tab_id, old_name });
                    }
                }
            }
        }
        rect
    }

    /// Creates a new tab (with its own folder) after the last one, switches
    /// to it and starts renaming it right away.
    fn new_tab(&mut self) {
        let id = new_tab_id(&self.config);
        let mut name = "New tab".to_string();
        let mut k = 2;
        while self.config.tabs.iter().any(|t| t.name == name) {
            name = format!("New tab {k}");
            k += 1;
        }

        let _ = config::ensure_tab_dir(&id);
        self.config.tabs.push(Tab::new(id, name));
        let _ = self.save_config();
        self.start_tab_rename(self.config.tabs.len() - 1);
    }

    /// Tab delete confirmation window. On confirmation the tab's folder
    /// (with its contents) goes to the Recycle Bin.
    fn tab_delete_dialog(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.tab_delete else {
            return;
        };
        let Some(index) = self.config.tabs.iter().position(|t| t.id == pending.tab_id) else {
            self.tab_delete = None;
            return;
        };
        let tab = self.config.tabs[index].clone();
        let count = entries::list(&tab).len();
        let error = pending.error.clone();

        let modal = egui::Modal::new(egui::Id::unique("cratel-delete-tab")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.heading(format!("Delete tab \"{}\"?", tab.name));
            ui.add_space(4.0);
            ui.label(match count {
                0 => "The tab is empty. Its folder will be moved to the Recycle Bin.".to_string(),
                1 => "Its 1 item will be moved to the Recycle Bin.".to_string(),
                n => format!("Its {n} items will be moved to the Recycle Bin."),
            });
            if let Some(err) = &error {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("Couldn't delete: {err}"),
                );
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() {
                    return Some(true);
                }
                if ui.button("Cancel").clicked() {
                    return Some(false);
                }
                None
            })
            .inner
        });

        match modal.inner {
            Some(true) => match self.delete_tab(index) {
                Ok(()) => self.tab_delete = None,
                Err(err) => {
                    if let Some(p) = self.tab_delete.as_mut() {
                        p.error = Some(err.to_string());
                    }
                }
            },
            Some(false) => self.tab_delete = None,
            None if modal.should_close() => self.tab_delete = None,
            None => {}
        }
    }

    fn delete_tab(&mut self, index: usize) -> std::io::Result<()> {
        if self.config.tabs.len() <= 1 {
            return Err(std::io::Error::other("the last tab can't be deleted"));
        }
        let tab_id = self.config.tabs[index].id.clone();
        if let Some(dir) = config::tab_dir(&tab_id) {
            if dir.exists() {
                platform::current::move_to_recycle_bin(&dir)?;
            }
        }

        let current_id = self.config.tabs[self.current_tab].id.clone();
        self.config.tabs.remove(index);
        self.current_tab = self
            .config
            .tabs
            .iter()
            .position(|t| t.id == current_id)
            .unwrap_or_else(|| index.min(self.config.tabs.len() - 1));
        self.clear_selection();
        self.renaming = None;
        if self
            .tab_renaming
            .as_ref()
            .is_some_and(|r| r.tab_id == tab_id)
        {
            self.tab_renaming = None;
        }
        // The tab is gone either way; a failed save has its own message and retry.
        let _ = self.save_config();
        Ok(())
    }

    fn entry_widget(
        &mut self,
        ui: &mut egui::Ui,
        tab_id: &str,
        entry: &Entry,
        all: &[Entry],
        icon_size: f32,
        list_view: bool,
    ) -> egui::Rect {
        let is_renaming = self
            .renaming
            .as_ref()
            .is_some_and(|r| r.entry_name == entry.name);
        let is_selected = self.is_selected(&entry.name);

        let ppp = ui.ctx().pixels_per_point();
        let icon = self.icon_texture(&entry.path, icon_px(icon_size, ppp));

        // Icon view label: at most two lines, the rest cut with "…" (as in
        // Explorer), full name in the tooltip. The tile reserves room for
        // both lines; longer names used to spill into the row below.
        const LABEL_ROWS: usize = 2;
        let tile_width = icon_size.max(72.0);
        let label_galley = (!list_view).then(|| {
            let mut job = egui::text::LayoutJob::single_section(
                entry.name.clone(),
                egui::TextFormat::simple(
                    egui::TextStyle::Body.resolve(ui.style()),
                    egui::Color32::PLACEHOLDER,
                ),
            );
            job.wrap.max_width = tile_width;
            job.wrap.max_rows = LABEL_ROWS;
            job.halign = egui::Align::Center;
            ui.fonts_mut(|f| f.layout_job(job))
        });
        let desired_size = if list_view {
            vec2(ui.available_width(), icon_size.max(20.0) + 10.0)
        } else {
            let row_height = ui.text_style_height(&egui::TextStyle::Body);
            let gap = ui.spacing().item_spacing.y;
            vec2(
                tile_width,
                icon_size + gap + LABEL_ROWS as f32 * row_height + 4.0,
            )
        };
        // While renaming, the tile doesn't capture clicks/drags; they belong
        // to the text field (selecting text with the mouse).
        let sense = if is_renaming {
            egui::Sense::hover()
        } else {
            egui::Sense::click_and_drag()
        };
        let (rect, mut response) = ui.allocate_exact_size(desired_size, sense);
        if self.scroll_to.as_deref() == Some(entry.name.as_str()) {
            // The smallest scroll that makes the entry fully visible.
            ui.scroll_to_rect(rect, None);
            self.scroll_to = None;
        }
        // Tooltip: full name (when the label is cut) and shortcut target /
        // address / file path. The target is read only on hover (and cached).
        if !is_renaming && response.hovered() {
            let elided = label_galley.as_ref().is_some_and(|g| g.elided);
            let target = self.entry_target(entry);
            if elided || target.is_some() {
                response = response.on_hover_ui(|ui| {
                    if elided {
                        ui.strong(&entry.name);
                    }
                    if let Some(target) = &target {
                        ui.label(target);
                    }
                });
            }
        }
        if !is_renaming && response.drag_started() {
            // Dragging a selected entry carries the whole selection; an
            // unselected one carries only itself (and becomes the only selected).
            let dragged = if is_selected {
                self.selected_entries(all)
            } else {
                vec![entry]
            };
            egui::DragAndDrop::set_payload(
                ui.ctx(),
                EntryDrag {
                    tab_id: tab_id.to_string(),
                    items: dragged
                        .iter()
                        .map(|e| (e.name.clone(), e.path.clone()))
                        .collect(),
                },
            );
        }
        // Drops (reorder, move from another tab) are handled by the panel
        // based on the pointer position; see `drop_slot`.

        let mut label_rect = None;
        if ui.is_rect_visible(rect) || is_renaming {
            if is_selected {
                ui.painter().rect_filled(
                    rect,
                    4.0,
                    ui.visuals().selection.bg_fill.linear_multiply(0.35),
                );
            } else if response.hovered() {
                ui.painter()
                    .rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            if response.dragged() {
                ui.painter().rect_stroke(
                    rect,
                    4.0,
                    ui.visuals().selection.stroke,
                    egui::StrokeKind::Inside,
                );
            }
            // Dashed keyboard cursor frame (Ctrl+arrows move it without
            // selecting, Ctrl+Space selects/deselects the entry under it).
            if self.show_focus && self.cursor.as_deref() == Some(entry.name.as_str()) {
                let r = rect.shrink(1.5);
                let corners = [
                    r.left_top(),
                    r.right_top(),
                    r.right_bottom(),
                    r.left_bottom(),
                    r.left_top(),
                ];
                let stroke = egui::Stroke::new(1.0, ui.visuals().selection.stroke.color);
                ui.painter()
                    .extend(egui::Shape::dashed_line(&corners, stroke, 3.0, 2.0));
            }
            let layout = if list_view {
                egui::Layout::left_to_right(egui::Align::Center)
            } else {
                egui::Layout::top_down(egui::Align::Center)
            };
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
            if let Some((tex, exact)) = &icon {
                // Cut (Ctrl+X) entries dimmed, as in Explorer.
                let is_cut = self
                    .cut
                    .as_ref()
                    .is_some_and(|(_, p)| p.contains(&entry.path));
                let tint = if is_cut {
                    egui::Color32::WHITE.gamma_multiply(0.45)
                } else {
                    egui::Color32::WHITE
                };
                let (icon_rect, _) =
                    child.allocate_exact_size(vec2(icon_size, icon_size), egui::Sense::hover());
                // A 1:1 image (at its own size, but no larger than the space;
                // an icon without a large variant stays small, centered, as
                // in Explorer); a stand-in image is stretched to fill it.
                let side = exact.map_or(icon_size, |px| (px as f32 / ppp).min(icon_size));
                let size = tex.resolution_vec2() / tex.resolution_vec2().max_elem() * side;
                // On whole screen pixels; otherwise a 1:1 image gets blurry.
                let min = ((icon_rect.center() - size / 2.0) * ppp).round() / ppp;
                egui::Image::new(tex)
                    .tint(tint)
                    .paint_at(&child, egui::Rect::from_min_size(min, size));
            } else {
                child.add_space(icon_size);
            }
            if is_renaming {
                self.rename_field(&mut child, tab_id, entry, list_view, rect.width());
            } else {
                let label = match label_galley {
                    Some(galley) => egui::Label::new(galley),
                    None => egui::Label::new(&entry.name).truncate(),
                };
                label_rect = Some(child.add(label.selectable(false)).rect);
            }
        }

        if is_renaming {
            return rect;
        }

        let modifiers = ui.input(|i| i.modifiers);
        if response.double_clicked() {
            self.pending_rename = None;
            self.select_only(&entry.name);
            self.open_entry(tab_id, entry);
        } else if response.clicked() && modifiers.command {
            // Ctrl+click: add/remove the entry, the selection stays.
            if is_selected {
                self.selected.retain(|n| n != &entry.name);
            } else {
                self.selected.push(entry.name.clone());
            }
            self.set_anchor(Some(entry.name.clone()));
            self.pending_rename = None;
        } else if response.clicked() && modifiers.shift {
            // Shift+click: range from the anchor to the clicked entry.
            let position = |name: &str| all.iter().position(|e| e.name == name);
            let here = position(&entry.name).unwrap_or(0);
            let from = self.anchor.as_deref().and_then(position).unwrap_or(here);
            self.selected = all[from.min(here)..=from.max(here)]
                .iter()
                .map(|e| e.name.clone())
                .collect();
            self.cursor = Some(entry.name.clone());
            self.pending_rename = None;
        } else if response.clicked() {
            // A second, slow click on the *name* of the only selected entry →
            // rename (after the double-click time, so a double-click still opens).
            let pointer = ui.input(|i| i.pointer.interact_pos());
            let on_label = label_rect.zip(pointer).is_some_and(|(r, p)| r.contains(p));
            let only_this = self.selected == [entry.name.as_str()];
            self.pending_rename = if only_this && on_label {
                let now = ui.input(|i| i.time);
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_secs_f64(RENAME_CLICK_DELAY));
                Some((entry.name.clone(), now + RENAME_CLICK_DELAY))
            } else {
                None
            };
            self.select_only(&entry.name);
        } else if response.secondary_clicked() || response.drag_started() {
            // A right-click / drag on a selected entry keeps the selection
            // (the menu and drag then apply to all of it).
            self.pending_rename = None;
            if !is_selected {
                self.select_only(&entry.name);
            }
        }
        // The keyboard menu (Shift+F10) opens at the entry, not the pointer;
        // a right-click turns it back into a normal one.
        if response.secondary_clicked() {
            self.keyboard_menu = None;
        }
        let keyboard = self.keyboard_menu_anchor(Some(&entry.name), || {
            egui::pos2(rect.left() + rect.width().min(96.0) * 0.5, rect.center().y)
        });
        let shown = keyboard_popup(egui::Popup::context_menu(&response), keyboard)
            .show(|ui| self.entry_context_menu(ui, tab_id, entry, all));
        if keyboard.is_some() && shown.is_none() {
            self.keyboard_menu = None;
        }
        rect
    }

    /// Saves the config when some tab's view settings changed, but not while
    /// the icon size slider is dragged (a save per step), only once the
    /// button is released.
    /// Also retries a failed save every `SAVE_RETRY_SECS`.
    fn save_changed_settings(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.unsaved {
            if self.now >= self.save_retry_at {
                let _ = self.save_config();
            }
            if self.unsaved {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    (self.save_retry_at - self.now).max(0.1),
                ));
            }
        } else if tab_settings(&self.config) != self.saved_settings {
            let _ = self.save_config();
        }
    }

    /// Saves the config. A failure is shown once in the status bar and then
    /// retried quietly by `save_changed_settings` until a save succeeds;
    /// every save writes the whole config, so nothing changed meanwhile is
    /// lost. When saving was turned off at startup (the settings file
    /// couldn't be read), the startup message already says so: no retries.
    fn save_config(&mut self) -> std::io::Result<()> {
        let result = config::write(&self.config);
        self.saved_settings = tab_settings(&self.config);
        match &result {
            Ok(()) => self.unsaved = false,
            Err(_) if config::saving_disabled() => {}
            Err(err) => {
                if !self.unsaved {
                    self.status = Some((format!("Couldn't save settings: {err}"), self.now + 8.0));
                }
                self.unsaved = true;
                self.save_retry_at = self.now + SAVE_RETRY_SECS;
            }
        }
        result
    }

    /// On Windows a theme sent to the window at startup (before it has focus)
    /// changes the title bar but doesn't repaint it; it stays light, with
    /// faded text, until minimized. Re-sending the theme after the first
    /// focus repaints the bar correctly.
    fn refresh_title_bar(&mut self, ctx: &egui::Context) {
        if self.title_bar_refreshed || ctx.input(|i| i.viewport().focused) != Some(true) {
            return;
        }
        self.title_bar_refreshed = true;
        ctx.send_viewport_cmd(ViewportCommand::SetTheme(match self.config.ui.theme {
            Theme::System => egui::SystemTheme::SystemDefault,
            Theme::Light => egui::SystemTheme::Light,
            Theme::Dark => egui::SystemTheme::Dark,
        }));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.now = ui.input(|i| i.time);
        self.track_geometry(ui.ctx());
        self.refresh_title_bar(ui.ctx());
        self.handle_drops(ui.ctx());
        self.drain_icon_results();
        self.prune_icon_cache(ui.ctx());
        // Before drawing: a menu closes on Escape only while being drawn.
        self.popup_open = egui::Popup::is_any_open(ui.ctx());
        self.window_keys(ui.ctx());
        // The keyboard cursor frame disappears on mouse use (as in Explorer).
        if ui.input(|i| i.pointer.any_pressed()) {
            self.show_focus = false;
        }
        // Ctrl+Z in the rename field belongs to the field (undoes typing).
        let editing = self.renaming.is_some()
            || self.tab_renaming.is_some()
            || self.tab_delete.is_some()
            || self.entry_delete.is_some()
            || self.hotkey_capture
            || ui.ctx().text_edit_focused();
        let dragging = egui::DragAndDrop::has_any_payload(ui.ctx());
        if !editing
            && !dragging
            && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Z))
        {
            self.undo(ui.ctx());
        }
        // Ctrl+C / Ctrl+X / Ctrl+V on entries; in an edit field they belong to it.
        // Ctrl+V is noted by the window (see `clipboard`), so always consume it.
        // egui also turns Shift+Delete into "cut"; we skip it here, since in
        // Explorer it's a permanent delete and someone might expect that.
        let paste = platform::current::clipboard::take_paste_request();
        let (copy, cut) = ui.input(|i| {
            let has = |event: &egui::Event| i.events.iter().any(|e| e == event);
            (
                has(&egui::Event::Copy),
                has(&egui::Event::Cut) && !i.modifiers.shift,
            )
        });
        // The clipboard changed since the cut (something else copied, pasted
        // in Explorer); the entries are no longer "cut".
        if self
            .cut
            .as_ref()
            .is_some_and(|(seq, _)| *seq != platform::current::clipboard::sequence())
        {
            self.cut = None;
        }
        if !editing && !dragging {
            if copy || cut {
                self.copy_selection(ui.ctx(), cut);
            }
            if paste {
                self.paste(ui.ctx());
            }
        }

        egui::Panel::top("tabs").show(ui, |ui| {
            ui.horizontal(|ui| {
                // Menu button first, from the right: it keeps its corner spot
                // no matter how many tabs there are.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.app_menu(ui);
                    self.search_field(ui);
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        self.tab_bar(ui)
                    });
                });
            });
        });

        self.tab_delete_dialog(ui.ctx());
        self.entry_delete_dialog(ui.ctx());
        self.status_bar(ui);

        egui::CentralPanel::default().show(ui, |ui| {
            let Some(tab) = self.config.tabs.get(self.current_tab).cloned() else {
                return;
            };
            // Panel background: a click deselects, right-click = the tab's view
            // settings (like Explorer's empty-space context menu).
            // Created before the entries, so the entries (drawn later) take
            // precedence for clicks.
            // Dragging over the background = rectangle selection (with Ctrl it
            // adds to the existing selection).
            let background = ui.interact(
                ui.max_rect(),
                ui.scope_id().with("tab-background"),
                egui::Sense::click_and_drag(),
            );
            let ctrl = ui.input(|i| i.modifiers.command);
            if background.clicked() && self.renaming.is_none() && !ctrl {
                self.clear_selection();
            }
            if background.drag_started() && self.renaming.is_none() {
                if let Some(start) = ui.input(|i| i.pointer.press_origin()) {
                    let base = if ctrl {
                        self.selected.clone()
                    } else {
                        Vec::new()
                    };
                    self.marquee = Some(Marquee { start, base });
                    self.pending_rename = None;
                }
            }
            if !background.dragged() {
                self.marquee = None;
            }
            // Dragged entry over the panel. Checked geometrically (panel rect),
            // not via the background's `dnd_hover_payload`: the background
            // doesn't "see" the pointer when an entry covers it, so a drop on
            // an entry was lost even though the panel showed it would accept it.
            let panel_rect = ui.max_rect();
            let pointer = ui
                .ctx()
                .pointer_latest_pos()
                .filter(|p| panel_rect.contains(*p));
            let released = ui.input(|i| i.pointer.any_released());
            let dragged =
                egui::DragAndDrop::payload::<EntryDrag>(ui.ctx()).filter(|_| pointer.is_some());

            // Entry brought from another tab (hovering over this one opened
            // it): a drop anywhere in the panel moves/copies it.
            if let Some(moved) = dragged.as_ref().filter(|d| d.tab_id != tab.id) {
                ui.painter().rect_stroke(
                    panel_rect,
                    4.0,
                    egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                    egui::StrokeKind::Inside,
                );
                show_copy_cursor(ui.ctx());
                if released {
                    egui::DragAndDrop::clear_payload(ui.ctx());
                    self.drop_entry_into_tab(ui.ctx(), moved, &tab.id);
                }
            }

            // Files from Explorer over the panel (not over a tab name) go to
            // this tab.
            if files_hovered(ui.ctx())
                && cursor_pos(ui.ctx()).is_some_and(|p| panel_rect.contains(p))
            {
                ui.painter().rect_stroke(
                    panel_rect,
                    4.0,
                    egui::Stroke::new(2.0, ui.visuals().selection.stroke.color),
                    egui::StrokeKind::Inside,
                );
            }

            let tab_index = self.current_tab;
            let mut undo_clicked = false;
            let mut paste_clicked = false;
            if background.secondary_clicked() {
                self.keyboard_menu = None;
                // As in Explorer: a right-click on empty space deselects; the
                // background menu doesn't act on the selection, so mustn't show it.
                if self.renaming.is_none() {
                    self.clear_selection();
                }
            }
            let keyboard =
                self.keyboard_menu_anchor(None, || panel_rect.left_top() + egui::vec2(24.0, 24.0));
            let menu_open = sticky_context_menu(&background, keyboard, |ui| {
                // As in Explorer: "Paste" and "Undo <action>" in the empty-space menu.
                let paste = egui::Button::new("Paste").shortcut_text("Ctrl+V");
                if ui.add_enabled(self.can_paste(), paste).clicked() {
                    paste_clicked = true;
                    ui.close();
                }
                if let Some(step) = self.undo.last() {
                    let button =
                        egui::Button::new(format!("Undo {}", step.label())).shortcut_text("Ctrl+Z");
                    if ui.add(button).clicked() {
                        undo_clicked = true;
                        ui.close();
                    }
                }
                ui.separator();
                if let Some(tab) = self.config.tabs.get_mut(tab_index) {
                    Self::tab_settings_menu(ui, tab);
                }
            });
            if keyboard.is_some() && !menu_open {
                self.keyboard_menu = None;
            }
            if paste_clicked {
                self.paste(ui.ctx());
                ui.ctx().request_repaint();
                return;
            }
            if undo_clicked {
                self.undo(ui.ctx());
                // The tab/entries may have changed; redraw.
                ui.ctx().request_repaint();
                return;
            }

            let mut entry_list = entries::list(&tab);
            let tab_has_entries = !entry_list.is_empty();
            // Search: only entries whose name contains the typed text.
            let query = self
                .search
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .map(str::to_lowercase);
            if let Some(query) = &query {
                entry_list.retain(|e| e.name.to_lowercase().contains(query));
            }
            let to_list = std::mem::take(&mut self.search_to_list);
            if entry_list.is_empty() {
                let text = if tab_has_entries {
                    "(no matches)"
                } else {
                    "(drop or paste files, shortcuts or web addresses here)"
                };
                ui.centered_and_justified(|ui| {
                    ui.add(egui::Label::new(text).selectable(false));
                });
                return;
            }
            if to_list {
                // Enter / Down arrow in the search field: first result.
                let first = entry_list[0].name.clone();
                self.select_only(&first);
                self.scroll_to = Some(first);
                self.show_focus = true;
            }
            let nav = self.handle_selection_keys(ui.ctx(), &tab.id, &entry_list);
            let icon_size = tab.icon_size as f32;
            let drawn_size = if tab.view == ViewMode::List {
                LIST_ICON_SIZE
            } else {
                icon_size
            };
            self.track_icon_px(ui.ctx(), icon_px(drawn_size, ui.ctx().pixels_per_point()));
            let order_names: Vec<String> = entry_list.iter().map(|e| e.name.clone()).collect();
            let list_view = tab.view == ViewMode::List;
            let mut slots: Vec<egui::Rect> = Vec::with_capacity(entry_list.len());
            // Vertical scroll bar when the entries don't fit in the window.
            // Drag-to-scroll stays on by default only for touch screens;
            // mouse dragging over the background is rectangle selection.
            // A thin handle shows even with the pointer outside the window (by
            // default egui hides it entirely then); it goes only when all fits.
            ui.spacing_mut().scroll.dormant_handle_opacity = 0.5;
            let scroll = egui::ScrollArea::vertical()
                .id_salt(("entries", &tab.id))
                .auto_shrink(false)
                .show(ui, |ui| {
                    if list_view {
                        for entry in &entry_list {
                            let size = LIST_ICON_SIZE;
                            slots.push(self.entry_widget(
                                ui,
                                &tab.id,
                                entry,
                                &entry_list,
                                size,
                                true,
                            ));
                        }
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for entry in &entry_list {
                                let rect = self.entry_widget(
                                    ui,
                                    &tab.id,
                                    entry,
                                    &entry_list,
                                    icon_size,
                                    false,
                                );
                                slots.push(rect);
                            }
                        });
                    }
                });
            if let Some(nav) = nav {
                let page = scroll.inner_rect.height();
                self.apply_nav(ui.ctx(), nav, &order_names, &slots, list_view, page);
            }
            // Keyboard menu for an entry that wasn't in the list (e.g.
            // filtered out): don't wait for it to show up someday.
            if self
                .keyboard_menu
                .as_ref()
                .is_some_and(|m| !m.opened && m.target.is_some())
            {
                self.keyboard_menu = None;
            }

            // Rectangle selection: entries whose tile intersects the rectangle.
            if let (Some(marquee), Some(now)) = (&self.marquee, ui.ctx().pointer_latest_pos()) {
                let rect = egui::Rect::from_two_pos(marquee.start, now).intersect(panel_rect);
                let mut selected = marquee.base.clone();
                for (name, slot) in order_names.iter().zip(&slots) {
                    if slot.intersects(rect) && !selected.contains(name) {
                        selected.push(name.clone());
                    }
                }
                self.selected = selected;
                let stroke = ui.visuals().selection.stroke;
                ui.painter()
                    .rect_filled(rect, 0.0, stroke.color.linear_multiply(0.15));
                ui.painter().rect_stroke(
                    rect,
                    0.0,
                    egui::Stroke::new(1.0, stroke.color),
                    egui::StrokeKind::Inside,
                );
            }

            // Reordering within a tab (only with "Custom order"; other sorts
            // set the order themselves). The insertion line and the drop are
            // computed from the same place, so the entry lands exactly where
            // the line was; without a line the drop does nothing.
            // While searching only some entries are visible; an order set on
            // such a list would lose the rest, so it isn't changed then.
            let own_drag = dragged
                .filter(|d| d.tab_id == tab.id && tab.sort == SortMode::Manual && query.is_none());
            if let (Some(drag), Some(pointer)) = (own_drag, pointer) {
                let gap = ui.spacing().item_spacing;
                let moved = drag.names();
                if let Some((before, [a, b])) =
                    drop_slot(&order_names, &slots, &moved, pointer, list_view, gap)
                {
                    ui.painter()
                        .line_segment([a, b], ui.visuals().selection.stroke);
                    if released {
                        egui::DragAndDrop::clear_payload(ui.ctx());
                        let order = entries::manual_order(&tab.id);
                        match entries::reorder(&tab.id, &order_names, &moved, before) {
                            Ok(()) => self.push_undo(UndoStep::Reorder {
                                tab_id: tab.id.clone(),
                                order,
                            }),
                            Err(err) => {
                                self.status = Some((
                                    format!("Couldn't save the order: {err}"),
                                    self.now + 6.0,
                                ));
                            }
                        }
                    }
                }
            }
        });
        self.save_changed_settings(ui.ctx());
    }

    fn on_exit(&mut self) {
        if let Some((pos, size)) = self.pending_geometry {
            self.config.ui.pos = Some(pos);
            self.config.ui.size = Some(size);
        }
        self.config.ui.last_tab = self.current_tab_id();
        // Nothing can show an error any more; a plain write.
        let _ = config::write(&self.config);
    }
}

#[cfg(test)]
mod tests {
    use super::{jump_target, nav_target, strip_step, Nav};
    use egui::{pos2, vec2, Rect};

    /// A grid of `count` 10×10 tiles, `per_row` per row.
    fn grid(count: usize, per_row: usize) -> Vec<Rect> {
        (0..count)
            .map(|i| {
                let (row, col) = (i / per_row, i % per_row);
                Rect::from_min_size(pos2(col as f32 * 10.0, row as f32 * 10.0), vec2(10.0, 10.0))
            })
            .collect()
    }

    #[test]
    fn grid_arrows_move_like_explorer() {
        // 0 1 2 3
        // 4 5 6 7
        // 8 9
        let g = grid(10, 4);
        let go = |cur, nav| nav_target(&g, cur, nav, false, 0.0);
        assert_eq!(go(5, Nav::Up), 1);
        assert_eq!(go(5, Nav::Down), 9);
        assert_eq!(go(7, Nav::Down), 9, "incomplete last row: nearest entry");
        assert_eq!(go(1, Nav::Up), 1, "first row: stays");
        assert_eq!(
            go(4, Nav::Left),
            3,
            "left from row start: end of previous row"
        );
        assert_eq!(go(3, Nav::Right), 4);
        assert_eq!(go(0, Nav::Left), 0);
        assert_eq!(go(9, Nav::Right), 9);
        assert_eq!(go(6, Nav::Home), 0);
        assert_eq!(go(6, Nav::End), 9);
    }

    #[test]
    fn page_keys_jump_by_visible_height() {
        let list = grid(20, 1);
        let go = |cur, nav, page| nav_target(&list, cur, nav, true, page);
        assert_eq!(go(0, Nav::PageDown, 35.0), 3);
        assert_eq!(go(10, Nav::PageUp, 35.0), 7);
        assert_eq!(go(0, Nav::PageDown, 5.0), 1, "at least one row");
        assert_eq!(go(18, Nav::PageDown, 35.0), 19);
        assert_eq!(go(19, Nav::PageDown, 35.0), 19);
    }

    #[test]
    fn list_view_ignores_left_right() {
        let list = grid(5, 1);
        assert_eq!(nav_target(&list, 2, Nav::Left, true, 0.0), 2);
        assert_eq!(nav_target(&list, 2, Nav::Right, true, 0.0), 2);
        assert_eq!(nav_target(&list, 2, Nav::Down, true, 0.0), 3);
    }

    #[test]
    fn strip_arrows_reveal_one_tab() {
        // Tabs every 50 pt, 120 pt of the bar visible.
        let spans: Vec<(f32, f32)> = (0..6)
            .map(|i| (i as f32 * 50.0, i as f32 * 50.0 + 45.0))
            .collect();
        // From the start: › reveals the whole third tab (end 145).
        assert_eq!(strip_step(&spans, 0.0, 120.0, true), 25.0);
        // Next: the fourth (end 195).
        assert_eq!(strip_step(&spans, 25.0, 120.0, true), 75.0);
        // At the end nothing changes.
        assert_eq!(strip_step(&spans, 175.0, 120.0, true), 175.0);
        // ‹ from 75: the second tab is hidden (start 50).
        assert_eq!(strip_step(&spans, 75.0, 120.0, false), 50.0);
        assert_eq!(strip_step(&spans, 50.0, 120.0, false), 0.0);
        assert_eq!(strip_step(&spans, 0.0, 120.0, false), 0.0);
    }

    #[test]
    fn typing_jumps_like_explorer() {
        let names = ["Calc", "calibre", "Converter", "draw.io", "Écran"];
        let jump = |cursor, typed| jump_target(&names, cursor, typed);
        assert_eq!(jump(None, "c"), Some(0));
        assert_eq!(jump(Some(0), "c"), Some(1), "same letter: next entry");
        assert_eq!(jump(Some(2), "c"), Some(0), "wraps to the start");
        assert_eq!(
            jump(Some(0), "ccc"),
            Some(1),
            "repeated letter keeps cycling"
        );
        assert_eq!(jump(Some(0), "cali"), Some(1));
        assert_eq!(
            jump(Some(1), "ca"),
            Some(1),
            "longer string stays while it matches"
        );
        assert_eq!(jump(Some(3), "co"), Some(2));
        assert_eq!(jump(None, "é"), Some(4), "case-insensitive");
        assert_eq!(jump(Some(0), "x"), None);
    }
}
