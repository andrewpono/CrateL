//! System tray icon ("Minimize to tray") and a global shortcut (Win+Alt+Space
//! by default) that hides/restores the window from any application.
//!
//! A hidden egui window gets no frames, so restoring can't go through `ui()`:
//! it's done directly with Win32 in the tray icon and shortcut event handlers.
//! Those events arrive on the main thread (from winit's message loop), hence
//! the state lives in a `thread_local`.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LWIN, VK_RWIN};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetSystemMetrics, IsIconic, IsWindowVisible, SetForegroundWindow,
    ShowWindow, SC_KEYMENU, SC_MINIMIZE, SM_CXSMICON, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    WM_SYSCOMMAND,
};

struct Tray {
    hwnd: isize,
    ctx: egui::Context,
    icon: TrayIcon,
    show_id: MenuId,
    quit_id: MenuId,
    /// Must stay alive while the shortcut should work (dropping it unregisters it).
    hotkeys: Option<GlobalHotKeyManager>,
    /// The currently registered shortcut.
    hotkey: Cell<Option<HotKey>>,
    /// Shortcut with the window in front: hide to tray (true) or to the taskbar.
    minimize_to_tray: Cell<bool>,
    /// A shortcut is being recorded in the ☰ menu (Alt+Space won't open the window menu).
    capturing: Cell<bool>,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

/// Creates the (hidden) tray icon and registers the `hotkey` shortcut. `Err` —
/// the tray is unavailable (the menu then has no "Minimize to tray");
/// `Ok(Some(..))` — the tray works, but the shortcut couldn't be set.
pub fn init(
    cc: &eframe::CreationContext<'_>,
    hotkey: &str,
    minimize_to_tray: bool,
) -> Result<Option<String>, String> {
    let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get(),
        _ => return Err("no native window".into()),
    };

    // Icon from the .exe resources (build.rs, id 1) at the system small-icon size —
    // Windows picks the ready 16/20/24 px frame from the .ico instead of shrinking 256 px.
    // Without the resource (e.g. a different build) — a PNG scaled down by the system.
    // SAFETY: a plain system metric query.
    let small = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16) as u32;
    let icon = match Icon::from_resource(1, Some((small, small))) {
        Ok(icon) => icon,
        Err(_) => {
            let image = eframe::icon_data::from_png_bytes(crate::APP_ICON_PNG)
                .map_err(|e| e.to_string())?;
            Icon::from_rgba(image.rgba, image.width, image.height).map_err(|e| e.to_string())?
        }
    };

    let show = MenuItem::new("Show CrateL", true, None);
    let quit = MenuItem::new("Quit", true, None);
    let menu = Menu::new();
    menu.append(&show).map_err(|e| e.to_string())?;
    menu.append(&quit).map_err(|e| e.to_string())?;

    let tray = TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("CrateL")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;
    let _ = tray.set_visible(false);

    TRAY.with(|cell| {
        *cell.borrow_mut() = Some(Tray {
            hwnd,
            ctx: cc.egui_ctx.clone(),
            icon: tray,
            show_id: show.id().clone(),
            quit_id: quit.id().clone(),
            hotkeys: GlobalHotKeyManager::new().ok(),
            hotkey: Cell::new(None),
            minimize_to_tray: Cell::new(minimize_to_tray),
            capturing: Cell::new(false),
        })
    });

    TrayIconEvent::set_event_handler(Some(|event| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            with_tray(show_window);
        }
    }));
    MenuEvent::set_event_handler(Some(Arc::new(|event: MenuEvent| {
        with_tray(|tray| {
            if event.id == tray.show_id {
                show_window(tray);
            } else if event.id == tray.quit_id {
                // A hidden window gets no frames, and closing (which saves
                // the config in `on_exit`) happens in a frame.
                show_window(tray);
                tray.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        })
    })));
    GlobalHotKeyEvent::set_event_handler(Some(|event: GlobalHotKeyEvent| {
        if event.state == HotKeyState::Pressed {
            with_tray(toggle_window);
        }
    }));
    // SAFETY: the main window lives until the program ends; the procedure holds
    // no pointers beyond what `with_tray` provides.
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as _), Some(minimize_proc), 1, 0);
    }

    Ok(set_hotkey(hotkey).err())
}

/// Intercepts minimizing (title bar button, window menu, clicking the taskbar
/// button): with "Minimize to tray" it hides the window to the tray instead of
/// minimizing it. egui gets no frames for a minimized window, so this can't
/// be done in `ui()`.
unsafe extern "system" fn minimize_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // A second instance asks us to show the window (`hand_off_to_running_instance`).
    if msg == super::show_instance_message() && msg != 0 {
        with_tray(show_window);
        return LRESULT(0);
    }
    if msg == WM_SYSCOMMAND {
        let command = (wparam.0 & 0xFFF0) as u32;
        let mut handled = false;
        with_tray(|tray| {
            if command == SC_MINIMIZE && tray.minimize_to_tray.get() {
                hide_window(tray);
                handled = true;
            } else if command == SC_KEYMENU && tray.capturing.get() {
                // A shortcut being recorded with Alt (e.g. Alt+Space) won't open the window menu.
                handled = true;
            }
        });
        if handled {
            return LRESULT(0);
        }
    }
    // SAFETY: passing the remaining messages on, as subclassing requires.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Replaces the global shortcut with `text` (e.g. "Ctrl+Shift+K"; empty — no
/// shortcut). On error the previous shortcut stays.
pub fn set_hotkey(text: &str) -> Result<(), String> {
    let new = parse_hotkey(text)?;
    let mut result = Err("the tray is unavailable".to_owned());
    with_tray(|tray| result = register(tray, new, text.trim()));
    result
}

/// "Minimize to tray": minimizing (the button, or the shortcut with the window
/// in front) hides the window to the tray instead of the taskbar.
pub fn set_minimize_to_tray(enabled: bool) {
    with_tray(|tray| tray.minimize_to_tray.set(enabled));
}

/// Recording a shortcut in the ☰ menu: Alt+key then won't open the window menu.
/// (The current shortcut is released separately by `set_hotkey("")`, so that
/// pressing it reaches the window instead of hiding it.)
pub fn set_capturing(on: bool) {
    with_tray(|tray| tray.capturing.set(on));
}

/// Whether the Windows key is down — egui doesn't report it as a modifier.
pub fn win_key_down() -> bool {
    // SAFETY: a plain keyboard state read.
    unsafe {
        (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
            || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0
    }
}

/// "Win" is "Super" on the library side. A shortcut without a modifier (just a
/// letter or Space) would take that key away from every application.
fn parse_hotkey(text: &str) -> Result<Option<HotKey>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let normalized = text
        .split('+')
        .map(|token| match token.trim().to_ascii_uppercase().as_str() {
            "WIN" | "WINDOWS" => "Super",
            _ => token.trim(),
        })
        .collect::<Vec<_>>()
        .join("+");
    let hotkey: HotKey = normalized
        .parse()
        .map_err(|_| format!("\"{text}\" is not a valid shortcut"))?;
    if hotkey.mods.is_empty() {
        return Err(format!("\"{text}\" needs Ctrl, Alt, Shift or Win"));
    }
    Ok(Some(hotkey))
}

fn register(tray: &Tray, new: Option<HotKey>, label: &str) -> Result<(), String> {
    let Some(manager) = &tray.hotkeys else {
        return Err("global shortcuts are unavailable".into());
    };
    let old = tray.hotkey.get();
    if old.map(|h| h.id) == new.map(|h| h.id) {
        return Ok(());
    }
    if let Some(old) = old {
        let _ = manager.unregister(old);
    }
    tray.hotkey.set(None);
    if let Some(hotkey) = new {
        if let Err(err) = manager.register(hotkey) {
            if let Some(old) = old {
                if manager.register(old).is_ok() {
                    tray.hotkey.set(Some(old));
                }
            }
            return Err(match err {
                global_hotkey::Error::AlreadyRegistered(_) => {
                    format!("{label} is used by another app")
                }
                other => format!("{label}: {other}"),
            });
        }
    }
    tray.hotkey.set(new);
    let tooltip = if new.is_some() {
        format!("CrateL ({label})")
    } else {
        "CrateL".to_owned()
    };
    let _ = tray.icon.set_tooltip(Some(tooltip));
    Ok(())
}

fn with_tray(f: impl FnOnce(&Tray)) {
    TRAY.with(|cell| {
        if let Ok(tray) = cell.try_borrow() {
            if let Some(tray) = tray.as_ref() {
                f(tray);
            }
        }
    });
}

fn hwnd(tray: &Tray) -> HWND {
    HWND(tray.hwnd as _)
}

fn hide_window(tray: &Tray) {
    let hwnd = hwnd(tray);
    // SAFETY: handle of the main window, which lives for the whole app lifetime.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let _ = tray.icon.set_visible(true);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn show_window(tray: &Tray) {
    let hwnd = hwnd(tray);
    // SAFETY: as above.
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        let _ = SetForegroundWindow(hwnd);
    }
    let _ = tray.icon.set_visible(false);
    // After a tray menu choice Windows doesn't always give focus via
    // SetForegroundWindow; winit forces it more reliably on `Focus`.
    // It runs in the next frame, on the now visible window.
    tray.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    tray.ctx.request_repaint();
}

/// Shortcut: window in front → to the tray or the taskbar (per
/// "Minimize to tray"); otherwise → to the front.
fn toggle_window(tray: &Tray) {
    let hwnd = hwnd(tray);
    // SAFETY: as above.
    let in_front = unsafe {
        IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && GetForegroundWindow() == hwnd
    };
    if !in_front {
        show_window(tray);
    } else if tray.minimize_to_tray.get() {
        hide_window(tray);
    } else {
        // SAFETY: as above.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
}
