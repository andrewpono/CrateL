//! Clipboard for entries (Ctrl+C / Ctrl+X / Ctrl+V) in the file format (CF_HDROP),
//! the same as Explorer's: what's copied in CrateL pastes in Explorer and
//! vice versa. Paste also reads text, for web addresses (`text`).
//!
//! Ctrl+V has to be caught by hand: egui-winit turns it into `Event::Paste`
//! only when the clipboard holds text or an image — with only files the
//! keypress is silently lost. So the window has a hooked procedure
//! (subclass) that notes Ctrl+V / Shift+Insert before winit gets them.

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::OnceLock;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::w;
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_INSERT, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, DragQueryFileW, SetWindowSubclass, DROPFILES, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, WM_KEYDOWN};

/// Standard file list format (a constant from `Win32_System_Ole`, which we
/// don't otherwise need).
const CF_HDROP: u32 = 15;
/// UTF-16 text (also a `Win32_System_Ole` constant).
const CF_UNICODETEXT: u32 = 13;
/// "Copy" / "Cut" for Explorer, in the "Preferred DropEffect" format.
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static PASTE_PRESSED: AtomicBool = AtomicBool::new(false);
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// Remembers the main window and starts catching Ctrl+V.
pub fn init(cc: &eframe::CreationContext<'_>) {
    let Ok(RawWindowHandle::Win32(handle)) = cc.window_handle().map(|h| h.as_raw()) else {
        return;
    };
    let hwnd = handle.hwnd.get();
    MAIN_HWND.store(hwnd, Ordering::Relaxed);
    let _ = CTX.set(cc.egui_ctx.clone());
    // SAFETY: the main window lives until the program ends; the procedure holds
    // no pointers (the state is in statics).
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as _), Some(key_proc), 2, 0);
    }
}

unsafe extern "system" fn key_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // Bit 30: the key was already down (auto-repeat) — paste only once.
    if msg == WM_KEYDOWN && (lparam.0 >> 30) & 1 == 0 {
        // SAFETY: a plain keyboard state read.
        let down = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) } < 0;
        let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
        let key = wparam.0 as u32;
        // Ctrl+Alt is AltGr (accented letters) — not a paste.
        let paste = (key == u32::from(b'V') && ctrl && !shift && !alt)
            || (key == u32::from(VK_INSERT.0) && shift && !ctrl && !alt);
        if paste {
            PASTE_PRESSED.store(true, Ordering::Relaxed);
            if let Some(ctx) = CTX.get() {
                ctx.request_repaint();
            }
        }
    }
    // SAFETY: passing the message on, as subclassing requires.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// Whether Ctrl+V (or Shift+Insert) was pressed since the last call.
pub fn take_paste_request() -> bool {
    PASTE_PRESSED.swap(false, Ordering::Relaxed)
}

/// An open clipboard; closed when it goes out of scope.
struct Clipboard;

impl Clipboard {
    /// Another app may be holding the clipboard right now — a few short retries.
    fn open() -> std::io::Result<Clipboard> {
        let hwnd = HWND(MAIN_HWND.load(Ordering::Relaxed) as _);
        let owner = (!hwnd.0.is_null()).then_some(hwnd);
        let mut last = None;
        for _ in 0..10 {
            // SAFETY: a plain API call; `Drop` closes it.
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Clipboard),
                Err(err) => last = Some(err),
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err(std::io::Error::other(
            last.map_or("the clipboard is busy".into(), |e| e.message()),
        ))
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by `Clipboard::open`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// A clipboard memory block holding `bytes`.
fn global_bytes(bytes: &[u8]) -> std::io::Result<HGLOBAL> {
    // SAFETY: writes exactly `bytes.len()` bytes into a freshly allocated
    // block of the same size.
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).map_err(std::io::Error::other)?;
        let ptr = GlobalLock(mem).cast::<u8>();
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(std::io::Error::other("out of memory"));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        Ok(mem)
    }
}

/// Hands the block to the clipboard; if that fails, the block must be freed here.
fn set_data(format: u32, mem: HGLOBAL) -> std::io::Result<()> {
    // SAFETY: the clipboard is open (the caller holds a `Clipboard`).
    unsafe {
        SetClipboardData(format, Some(HANDLE(mem.0))).map_err(|err| {
            let _ = GlobalFree(Some(mem));
            std::io::Error::other(err)
        })?;
    }
    Ok(())
}

/// Puts files on the clipboard the way Explorer's "Copy" (or, with `cut`,
/// "Cut") does.
pub fn copy_files(paths: &[PathBuf], cut: bool) -> std::io::Result<()> {
    // DROPFILES, followed by NUL-separated UTF-16 paths, ending with a
    // double NUL.
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    // SAFETY: DROPFILES is a plain (packed) C struct, with no pointers.
    let mut bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const DROPFILES).cast::<u8>(),
            std::mem::size_of::<DROPFILES>(),
        )
    }
    .to_vec();
    for path in paths {
        for unit in path.as_os_str().encode_wide().chain([0]) {
            bytes.extend(unit.to_le_bytes());
        }
    }
    bytes.extend([0, 0]);

    let _clipboard = Clipboard::open()?;
    // SAFETY: the clipboard is open.
    unsafe { EmptyClipboard() }.map_err(std::io::Error::other)?;
    set_data(CF_HDROP, global_bytes(&bytes)?)?;
    if let Some(format) = drop_effect_format() {
        let value = if cut {
            DROPEFFECT_MOVE
        } else {
            DROPEFFECT_COPY
        };
        let _ = global_bytes(&value.to_le_bytes()).and_then(|m| set_data(format, m));
    }
    Ok(())
}

fn drop_effect_format() -> Option<u32> {
    // SAFETY: a plain API call with a constant string.
    let format = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    (format != 0).then_some(format)
}

/// Whether the files on the clipboard were cut (Ctrl+X) rather than copied.
/// Explorer sets COPY|LINK for "Copy" and MOVE alone for "Cut".
pub fn is_cut() -> bool {
    let Some(format) = drop_effect_format() else {
        return false;
    };
    let Ok(_clipboard) = Clipboard::open() else {
        return false;
    };
    // SAFETY: the clipboard is open; the block belongs to the clipboard and we
    // only read it (locked while reading 4 bytes).
    unsafe {
        let Ok(handle) = GetClipboardData(format) else {
            return false;
        };
        let mem = HGLOBAL(handle.0);
        let ptr = GlobalLock(mem).cast::<u32>();
        if ptr.is_null() {
            return false;
        }
        let effect = ptr.read_unaligned();
        let _ = GlobalUnlock(mem);
        effect & DROPEFFECT_MOVE != 0 && effect & DROPEFFECT_COPY == 0
    }
}

/// Clipboard change counter — grows with every change of its contents
/// (tells whether the cut entries are still there).
pub fn sequence() -> u32 {
    // SAFETY: a plain query with no arguments.
    unsafe { GetClipboardSequenceNumber() }
}

/// Empties the clipboard — as Explorer does after pasting cut files
/// (a second paste would have nothing left to move).
pub fn clear() {
    if let Ok(_clipboard) = Clipboard::open() {
        // SAFETY: the clipboard is open.
        let _ = unsafe { EmptyClipboard() };
    }
}

/// Whether the clipboard holds files (e.g. copied in Explorer).
pub fn has_files() -> bool {
    // SAFETY: a plain query; doesn't need an open clipboard.
    unsafe { IsClipboardFormatAvailable(CF_HDROP).is_ok() }
}

/// Files from the clipboard (empty if there are none).
pub fn files() -> Vec<PathBuf> {
    if !has_files() {
        return Vec::new();
    }
    let Ok(_clipboard) = Clipboard::open() else {
        return Vec::new();
    };
    // SAFETY: the clipboard is open; the CF_HDROP handle belongs to it and is
    // valid until it's closed — we only read it via DragQueryFileW.
    unsafe {
        let Ok(handle) = GetClipboardData(CF_HDROP) else {
            return Vec::new();
        };
        let hdrop = HDROP(handle.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        (0..count)
            .filter_map(|i| {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                let written = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                (written > 0).then(|| PathBuf::from(OsString::from_wide(&buf[..written])))
            })
            .collect()
    }
}

/// Text on the clipboard (e.g. an address copied in a browser), if any.
pub fn text() -> Option<String> {
    // SAFETY: a plain query; doesn't need an open clipboard.
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.ok()?;
    let _clipboard = Clipboard::open().ok()?;
    // SAFETY: the clipboard is open; the block belongs to it and we only read
    // it while locked, up to its first NUL and never past its size.
    unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
        let mem = HGLOBAL(handle.0);
        let ptr = GlobalLock(mem).cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(ptr, GlobalSize(mem) / 2);
        let len = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..len]);
        let _ = GlobalUnlock(mem);
        Some(text)
    }
}

/// Cursor position relative to the window's client area, in physical pixels.
/// Files dragged from Explorer give the window no mouse move events, so this
/// is the only way to know which tab they're over.
pub fn cursor_in_window() -> Option<[f32; 2]> {
    let hwnd = HWND(MAIN_HWND.load(Ordering::Relaxed) as _);
    if hwnd.0.is_null() {
        return None;
    }
    let mut point = POINT::default();
    // SAFETY: plain API calls on a valid window handle.
    unsafe {
        GetCursorPos(&mut point).ok()?;
        if !ScreenToClient(hwnd, &mut point).as_bool() {
            return None;
        }
    }
    Some([point.x as f32, point.y as f32])
}
