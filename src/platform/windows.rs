//! Windows shell integration: creating shortcuts (.lnk), the native
//! "Properties" window, deleting to the Recycle Bin, and other file operations.
//!
//! We deliberately do NOT implement the full native context menu here
//! (IContextMenu/TrackPopupMenuEx) — CrateL's menu is drawn by egui with
//! built-in actions (Open/Rename/Copy/Delete...), and only "Properties"
//! opens the real native system window, as in DeskL.
//!
//! `as_chunks` (clippy's suggestion instead of `chunks_exact`) is unstable on
//! stable Rust, so this lint is disabled here — applying the suggestion
//! would break the build.
#![allow(clippy::chunks_exact_to_as_chunks)]

pub mod clipboard;
pub mod tray;

use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, IShellLinkW, SHCreateItemFromParsingName, SHGetFileInfoW,
    SHGetImageList, ShellExecuteExW, ShellLink, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW,
    SHFILEINFOW, SHGFI_SYSICONINDEX, SHIL_JUMBO, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, HICON, ICONINFO, SW_SHOWNORMAL,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pcwstr(buf: &[u16]) -> PCWSTR {
    PCWSTR(buf.as_ptr())
}

/// Returns a file's native icon as an RGBA buffer (width, height, pixels),
/// ready to pass to `egui::ColorImage::from_rgba_unmultiplied`.
///
/// Takes the "jumbo" (256x256) variant from the shell's system image list
/// instead of the 32x32 icon (which would need upscaling) — the same idea as in
/// DeskL. `windows-rs` exposes `IImageList` as a plain, typed COM interface,
/// so no vtable poking is needed.
///
/// Parallel `SHGetFileInfoW` calls from several threads, before the shell has
/// created the system image list in this process, randomly return 0 (measured:
/// 8 threads cold — nearly every icon failed). So calls go under a lock until
/// one succeeds; after that they run in parallel (measured after such a
/// "warm-up": 0 failures with 2–16 threads). Just in case, a failed
/// extraction is also retried.
pub fn native_icon_rgba(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARMED_UP: AtomicBool = AtomicBool::new(false);
    static WARM_UP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    const ATTEMPTS: u32 = 3;

    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        let result = if WARMED_UP.load(Ordering::Acquire) {
            native_icon_rgba_once(path)
        } else {
            let _guard = WARM_UP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let result = native_icon_rgba_once(path);
            if result.is_some() {
                WARMED_UP.store(true, Ordering::Release);
            }
            result
        };
        if result.is_some() {
            return result;
        }
    }
    None
}

fn native_icon_rgba_once(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let path_w = wide(path);
        let mut shfi = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            pcwstr(&path_w),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        );
        if ok == 0 {
            return None;
        }

        let image_list: IImageList = SHGetImageList(SHIL_JUMBO as i32).ok()?;
        let hicon = image_list.GetIcon(shfi.iIcon, ILD_TRANSPARENT.0).ok()?;

        let rgba = hicon_to_rgba(hicon);
        let _ = DestroyIcon(hicon);
        rgba.map(|(w, h, buf)| crop_padded_icon(w, h, buf))
    }
}

/// For programs without a large icon the "jumbo" (256x256) list returns their
/// largest one (e.g. 32x32) pasted into the top-left corner of a transparent
/// 256x256 canvas — scaled down to a tile, only a few pixels of it remained.
/// If all content fits in the top-left quarter, we crop the image to the
/// smallest standard icon size that covers that content.
fn crop_padded_icon(w: u32, h: u32, buf: Vec<u8>) -> (u32, u32, Vec<u8>) {
    const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 96, 128];
    let (mut right, mut bottom) = (0, 0);
    for (i, px) in buf.chunks_exact(4).enumerate() {
        if px[3] != 0 {
            let (x, y) = (i as u32 % w, i as u32 / w);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    let extent = right.max(bottom);
    if extent == 0 || extent > w / 2 || extent > h / 2 {
        return (w, h, buf);
    }
    let Some(&size) = SIZES.iter().find(|&&s| s >= extent) else {
        return (w, h, buf);
    };
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for row in buf.chunks_exact((w * 4) as usize).take(size as usize) {
        out.extend_from_slice(&row[..(size * 4) as usize]);
    }
    (size, size, out)
}

/// A file's icon at exactly `px`×`px` pixels, as Explorer would draw it: the
/// shell picks the variant hand-drawn for that size (e.g. 32x32), and if
/// there is none — shrinks the nearest larger one.
///
/// Calls run one at a time, under a lock. Parallel `GetImage` calls from
/// several threads, before the shell has "warmed up", return the generic
/// unknown-file icon instead of the program's — with no error (measured:
/// 4 threads in a fresh process — 13 of 15 icons wrong; one at a time — 0).
/// It also happened in a long-running program, not just at startup, so the
/// lock is permanent, not just until the first success as in `native_icon_rgba`.
/// Cost: ~8–26 ms per icon in the background (Arke does the same: one icon thread).
pub fn native_icon_at_size(path: &str, px: u32) -> Option<(u32, u32, Vec<u8>)> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        let path_w = wide(path);
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(pcwstr(&path_w), None).ok()?;
        let size = SIZE {
            cx: px as i32,
            cy: px as i32,
        };
        let hbm = factory.GetImage(size, SIIGBF_ICONONLY).ok()?;
        let rgba = bitmap_rgba(hbm).map(opaque_if_no_alpha);
        let _ = DeleteObject(hbm.into());
        rgba
    }
}

/// Old icons without an alpha channel (all zeros) — otherwise the whole icon
/// would be invisible. Applies to both paths: large (HICON) and exact size.
fn opaque_if_no_alpha((width, height, mut buf): (u32, u32, Vec<u8>)) -> (u32, u32, Vec<u8>) {
    if !buf.chunks_exact(4).any(|px| px[3] != 0) {
        for px in buf.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    (width, height, buf)
}

/// Converts an HICON to an RGBA buffer, keeping the alpha channel.
unsafe fn hicon_to_rgba(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    let mut info = ICONINFO::default();
    unsafe {
        GetIconInfo(hicon, &mut info).ok()?;
    }
    let result = unsafe { bitmap_rgba(info.hbmColor) }.map(opaque_if_no_alpha);
    unsafe {
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
    }
    result
}

/// Reads a 32-bit GDI bitmap as RGBA, rows top-down.
unsafe fn bitmap_rgba(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.0.is_null() {
        return None;
    }
    let result = (|| unsafe {
        // First a "probe" without a buffer, to learn the bitmap size.
        let mut probe = BITMAPINFO::default();
        probe.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        if GetDIBits(hdc, hbm, 0, 0, None, &mut probe, DIB_RGB_COLORS) == 0 {
            return None;
        }
        let width = probe.bmiHeader.biWidth;
        let height = probe.bmiHeader.biHeight.abs();
        if width <= 0 || height <= 0 {
            return None;
        }
        let (width, height) = (width as u32, height as u32);

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width as i32;
        bmi.bmiHeader.biHeight = -(height as i32); // top-down, no row flipping
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = 0; // BI_RGB

        let mut buf = vec![0u8; (width * height * 4) as usize];
        if GetDIBits(
            hdc,
            hbm,
            0,
            height,
            Some(buf.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        ) == 0
        {
            return None;
        }
        // GDI returns BGRA — convert to RGBA for egui.
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some((width, height, buf))
    })();
    unsafe {
        let _ = DeleteDC(hdc);
    }
    result
}

fn win_err(e: windows::core::Error) -> std::io::Error {
    std::io::Error::other(e)
}

/// Creates a Windows shortcut file (.lnk) at `link_path`, pointing to `target`.
pub fn create_shortcut(target: &Path, link_path: &Path) -> std::io::Result<()> {
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(win_err)?;

        let target_w = wide(&target.to_string_lossy());
        link.SetPath(pcwstr(&target_w)).map_err(win_err)?;

        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                let dir_w = wide(&parent.to_string_lossy());
                let _ = link.SetWorkingDirectory(pcwstr(&dir_w));
            }
        }

        let persist: IPersistFile = link.cast().map_err(win_err)?;
        let link_path_w = wide(&link_path.to_string_lossy());
        persist
            .Save(PCWSTR(link_path_w.as_ptr()), true)
            .map_err(win_err)?;
    }
    Ok(())
}

/// Opens a file/folder/URL as if it were clicked in Explorer.
/// No verb — ShellExecute uses the default one, as on a double-click. An explicit
/// "open" would bypass an Explorer replacement for folders (it sets its own
/// default verb, while "open" stays Explorer's).
pub fn open_path(path: &Path) {
    let file = wide(&path.to_string_lossy());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpFile: pcwstr(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// Opens an address (`https://…`, `mailto:…`) in the program registered for
/// its scheme — the default browser for web links.
pub fn open_url(url: &str) {
    let file = wide(url);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpFile: pcwstr(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// The default browser's program: what opens `http` links, honoring the
/// user's choice in Settings (`ASSOCF_IS_PROTOCOL`). `None` if it isn't a
/// plain file (nothing registered, or an unusual handler).
pub fn default_browser() -> Option<PathBuf> {
    use windows::core::{w, PWSTR};
    use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_IS_PROTOCOL, ASSOCSTR_EXECUTABLE};
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer and its length in characters are passed together.
    unsafe {
        AssocQueryStringW(
            ASSOCF_IS_PROTOCOL,
            ASSOCSTR_EXECUTABLE,
            w!("http"),
            w!("open"),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
        .ok()
        .ok()?;
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    let path = PathBuf::from(String::from_utf16_lossy(&buf[..end]));
    path.is_file().then_some(path)
}

/// Runs a file with elevated privileges (asks for UAC consent).
pub fn run_as_admin(path: &Path) {
    let verb = wide("runas");
    let file = wide(&path.to_string_lossy());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        lpVerb: pcwstr(&verb),
        lpFile: pcwstr(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// Opens the native Windows "Properties" window for the given path.
pub fn show_properties(path: &Path) {
    let verb = wide("properties");
    let file = wide(&path.to_string_lossy());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        hwnd: HWND::default(),
        lpVerb: pcwstr(&verb),
        lpFile: pcwstr(&file),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        let _ = ShellExecuteExW(&mut info);
    }
}

/// Shows a file in its folder ("Open file location"). In Explorer — with the
/// file selected (SHOpenFolderAndSelectItems also reuses an already open
/// window of that folder). When another file manager opens folders, we open
/// just the folder in it: selection can't be requested in a way common to
/// all such programs.
pub fn show_in_folder(path: &Path) {
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

    if folders_open_in_explorer() {
        let path_w = wide(&path.to_string_lossy());
        // SAFETY: COM is initialized on the UI thread; pidl is freed below.
        unsafe {
            let pidl = ILCreateFromPathW(pcwstr(&path_w));
            if !pidl.is_null() {
                // No item list: `pidl` points to the file itself — Explorer
                // opens its folder and selects it.
                let shown = SHOpenFolderAndSelectItems(pidl, None, 0);
                ILFree(Some(pidl));
                if shown.is_ok() {
                    return;
                }
            }
        }
    }
    if let Some(parent) = path.parent() {
        open_path(parent);
    }
}

/// Whether Explorer is the default action for folders. Replacements (Directory
/// Opus, XYplorer, Files...) set their own default verb in `Directory\shell`
/// or replace the `Folder\shell\open` command.
fn folders_open_in_explorer() -> bool {
    // "none" in Directory\shell is a standard Windows value: no default of its
    // own — Folder\shell applies.
    let explicit = |class: &str| {
        reg_string(&format!("{class}\\shell"), None)
            .filter(|verb| !verb.is_empty() && !verb.eq_ignore_ascii_case("none"))
            .map(|verb| (class.to_string(), verb))
    };
    let (class, verb) = explicit("Directory")
        .or_else(|| explicit("Folder"))
        .unwrap_or_else(|| ("Folder".into(), "open".into()));
    is_explorer_verb(&class, &verb)
}

/// Explorer's verbs go through its ExecuteFolder object
/// (DelegateExecute) or directly through explorer.exe.
fn is_explorer_verb(class: &str, verb: &str) -> bool {
    const EXECUTE_FOLDER: &str = "{11dbb47c-a525-400b-9e80-a54615a090c0}";
    let command = format!("{class}\\shell\\{verb}\\command");
    if let Some(delegate) = reg_string(&command, Some("DelegateExecute")) {
        return delegate.eq_ignore_ascii_case(EXECUTE_FOLDER);
    }
    match reg_string(&command, None) {
        Some(line) => line.to_ascii_lowercase().contains("explorer.exe"),
        // No command (a verb without a command key) — nothing points to
        // a replacement, so it's Explorer.
        None => true,
    }
}

/// A string value from HKEY_CLASSES_ROOT (`None` as the name = the key's
/// default value); `None` if the key or value doesn't exist.
fn reg_string(subkey: &str, value: Option<&str>) -> Option<String> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ};

    let subkey_w = wide(subkey);
    let value_w = value.map(wide);
    let value_p = value_w.as_deref().map_or(PCWSTR::null(), pcwstr);
    let mut buf = [0u16; 512];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer and its size in bytes are passed together; RRF_RT_REG_SZ
    // guarantees null termination.
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            pcwstr(&subkey_w),
            value_p,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    status.is_ok().then(|| from_wide(&buf))
}

/// Moves a file to the Recycle Bin (undoable) instead of deleting it
/// permanently.
pub fn move_to_recycle_bin(path: &Path) -> std::io::Result<()> {
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FO_DELETE, SHFILEOPSTRUCTW,
    };

    // SHFileOperationW expects a NUL-separated path list ending with a
    // double NUL, even for a single file.
    let mut from = wide(&path.to_string_lossy());
    from.push(0);

    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: pcwstr(&from),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0) as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(std::io::Error::other(format!(
            "SHFileOperationW failed with code {code}"
        )));
    }
    Ok(())
}

/// Initializes COM for the current thread (required by IShellLinkW etc.).
/// Called once, at app startup.
pub fn init_com() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    unsafe {
        // An error (e.g. "already initialized in another mode") isn't fatal —
        // we just use the existing one.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// Releases COM for the current thread. Called at the end of short-lived
/// worker threads (e.g. extracting icons in the background) that called
/// `init_com` themselves.
pub fn uninit_com() {
    use windows::Win32::System::Com::CoUninitialize;
    unsafe {
        CoUninitialize();
    }
}

/// Name of the registered "show yourself" message that a second instance
/// broadcasts to the first (handled in `tray::minimize_proc`).
const SHOW_INSTANCE_MESSAGE: &str = "CrateL.ShowInstance";

/// ID of the "show yourself" message (the same in all processes of the session).
pub fn show_instance_message() -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW;
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name = wide(SHOW_INSTANCE_MESSAGE);
        // SAFETY: a plain call with a valid, null-terminated string.
        unsafe { RegisterWindowMessageW(pcwstr(&name)) }
    })
}

/// Only one instance per user session: the first creates a named mutex
/// (held until the process ends), the next finds it — it then asks the first
/// to show its window (even if hidden to the tray) and returns `true`, and
/// `main` exits without opening its own window. The message goes to all
/// top-level windows (HWND_BROADCAST) — finding the window by title would
/// also hit e.g. an Explorer window showing a "CrateL" folder.
pub fn hand_off_to_running_instance() -> bool {
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, LPARAM, WPARAM};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, PostMessageW, ASFW_ANY, HWND_BROADCAST,
    };
    let name = wide("Local\\CrateL.SingleInstance");
    // SAFETY: plain Win32 calls; the mutex handle is deliberately not
    // closed — it must exist until the process ends.
    unsafe {
        let created = CreateMutexW(None, false, pcwstr(&name));
        if created.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            // The first instance (or the mutex couldn't be created — then
            // a second instance is better than none).
            return false;
        }
        // The process the user just launched may pass the right to come
        // to the foreground on to the first one.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let message = show_instance_message();
        if message != 0 {
            let _ = PostMessageW(Some(HWND_BROADCAST), message, WPARAM(0), LPARAM(0));
        }
    }
    true
}

/// Segoe UI from the system fonts folder (`%WINDIR%\Fonts\segoeui.ttf`).
/// The license doesn't allow bundling it into the .exe, but using the copy
/// from the user's Windows is fine. `None` if the file can't be read.
pub fn segoe_ui_font() -> Option<Vec<u8>> {
    let windir = std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot"))?;
    std::fs::read(Path::new(&windir).join("Fonts").join("segoeui.ttf")).ok()
}

/// A .lnk shortcut's target (the path, with arguments if any) — for the entry's tooltip.
/// `None` if the shortcut doesn't point to a path (e.g. Store apps, Control
/// Panel items) or can't be read.
pub fn shortcut_target(link: &Path) -> Option<String> {
    let (shell_link, path) = load_shortcut(link)?;
    // SAFETY: the buffer has a fixed size, and GetArguments truncates to it.
    unsafe {
        let mut args = [0u16; 1024];
        let args = match shell_link.GetArguments(&mut args) {
            Ok(()) => from_wide(&args),
            Err(_) => String::new(),
        };
        Some(if args.is_empty() {
            path
        } else {
            format!("{path} {args}")
        })
    }
}

/// Just the .lnk shortcut target's path (no arguments) — for "Open file
/// location". `None` as in `shortcut_target`.
pub fn shortcut_path(link: &Path) -> Option<PathBuf> {
    load_shortcut(link).map(|(_, path)| PathBuf::from(path))
}

/// Loads a .lnk shortcut; returns it along with its (non-empty) target path.
fn load_shortcut(link: &Path) -> Option<(IShellLinkW, String)> {
    use windows::Win32::System::Com::STGM_READ;
    // SAFETY: COM is initialized on the UI thread (`init_com` in `main`);
    // the buffer has a fixed size, and GetPath truncates to it.
    unsafe {
        let shell_link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = shell_link.cast().ok()?;
        let link_w = wide(&link.to_string_lossy());
        persist.Load(pcwstr(&link_w), STGM_READ).ok()?;
        let mut path = [0u16; 1024];
        shell_link
            .GetPath(&mut path, std::ptr::null_mut(), 0)
            .ok()?;
        let path = from_wide(&path);
        (!path.is_empty()).then_some((shell_link, path))
    }
}

/// A string from a null-terminated UTF-16 buffer.
fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn native_icon_rgba_extracts_jumbo_icon() {
        // notepad.exe always exists and always has an icon — a good, stable
        // test target independent of this repo's contents.
        let path = format!(
            "{}\\System32\\notepad.exe",
            std::env::var("windir").unwrap()
        );
        let (w, h, rgba) = native_icon_rgba(&path).expect("notepad.exe should have an icon");

        assert!(w >= 16 && h >= 16, "unexpectedly tiny icon: {w}x{h}");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        // Jumbo (256x256) should have a real alpha channel (not all 0 or all 255).
        let alphas: Vec<u8> = rgba.chunks_exact(4).map(|px| px[3]).collect();
        assert!(alphas.iter().any(|&a| a > 0), "icon is fully transparent");
    }

    #[test]
    fn crop_padded_icon_cuts_small_icon_out_of_jumbo_canvas() {
        // 30x28 of content in the top-left corner of a 256x256 canvas → cropped to 32x32.
        let mut buf = vec![0u8; 256 * 256 * 4];
        for y in 0..28 {
            for x in 0..30 {
                buf[(y * 256 + x) * 4..][..4].copy_from_slice(&[1, 2, 3, 255]);
            }
        }
        let (w, h, out) = crop_padded_icon(256, 256, buf);
        assert_eq!((w, h), (32, 32));
        assert_eq!(out.len(), 32 * 32 * 4);
        assert_eq!(&out[..4], &[1, 2, 3, 255]);
        assert_eq!(out[(27 * 32 + 29) * 4 + 3], 255);
        assert_eq!(out[(27 * 32 + 30) * 4 + 3], 0);

        // A real large icon (content beyond the quarter) stays unchanged.
        let mut big = vec![0u8; 256 * 256 * 4];
        big[(200 * 256 + 200) * 4 + 3] = 255;
        assert_eq!(crop_padded_icon(256, 256, big).0, 256);
    }

    /// Regression: in a fresh process, parallel `GetImage` calls from several
    /// threads (how the Sharp threads in `icons.rs` fetch icons) returned the
    /// generic "unknown file" icon instead of the program's. It only shows in a
    /// "cold" process — in this one the other tests have already warmed up the
    /// shell — so the actual test runs in a new process of this binary.
    #[test]
    fn native_icon_at_size_parallel_cold_start_gets_real_icons() {
        let (_, module) = module_path!().split_once("::").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                &format!("{module}::cold_parallel_icons_at_size"),
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success(), "cold_parallel_icons_at_size failed");
    }

    #[test]
    #[ignore = "run in a fresh process by native_icon_at_size_parallel_cold_start_gets_real_icons"]
    fn cold_parallel_icons_at_size() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        let windir = std::env::var("windir").unwrap();
        let system32 = [
            "notepad", "calc", "cmd", "mspaint", "taskmgr", "charmap", "mmc", "control",
            "msinfo32", "magnify", "osk", "perfmon", "resmon", "dxdiag", "eventvwr", "cleanmgr",
            "dfrgui", "mstsc", "narrator",
        ]
        .map(|name| format!("{windir}\\System32\\{name}.exe"));
        let paths: Vec<String> = system32
            .into_iter()
            .chain([
                format!("{windir}\\explorer.exe"),
                format!("{windir}\\regedit.exe"),
            ])
            .filter(|p| Path::new(p).exists())
            .collect();
        assert!(paths.len() >= 8, "too few test programs: {paths:?}");

        // Four threads take successive files from a shared list — as in icons.rs.
        let next = AtomicUsize::new(0);
        let parallel = Mutex::new(vec![None; paths.len()]);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    init_com();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        let icon = native_icon_at_size(path, 32);
                        parallel.lock().unwrap()[i] = icon;
                    }
                    uninit_com();
                });
            }
        });

        // Now, in the warmed-up process, one at a time — the reference to compare.
        init_com();
        let wrong: Vec<&String> = parallel
            .into_inner()
            .unwrap()
            .into_iter()
            .zip(&paths)
            .filter(|(icon, path)| *icon != native_icon_at_size(path, 32))
            .map(|(_, path)| path)
            .collect();
        assert!(wrong.is_empty(), "wrong icons in parallel: {wrong:?}");
    }

    #[test]
    fn icon_without_alpha_becomes_opaque_and_real_alpha_stays() {
        let none = opaque_if_no_alpha((2, 1, vec![10, 20, 30, 0, 40, 50, 60, 0]));
        assert_eq!(none.2, [10, 20, 30, 255, 40, 50, 60, 255]);
        let real = opaque_if_no_alpha((2, 1, vec![10, 20, 30, 0, 40, 50, 60, 128]));
        assert_eq!(real.2, [10, 20, 30, 0, 40, 50, 60, 128]);
    }

    #[test]
    fn native_icon_rgba_concurrent_calls_all_succeed() {
        // Regression: parallel icon extraction from many threads (as the UI does)
        // randomly failed in `SHGetFileInfoW` for some files.
        let windir = std::env::var("windir").unwrap();
        let paths = [
            format!("{windir}\\System32\\notepad.exe"),
            format!("{windir}\\System32\\calc.exe"),
            format!("{windir}\\System32\\cmd.exe"),
            format!("{windir}\\explorer.exe"),
            format!("{windir}\\regedit.exe"),
            format!("{windir}\\System32\\mspaint.exe"),
        ];
        let handles: Vec<_> = paths
            .iter()
            .cycle()
            .take(24)
            .cloned()
            .map(|p| {
                std::thread::spawn(move || {
                    init_com();
                    let ok = native_icon_rgba(&p).is_some();
                    uninit_com();
                    (p, ok)
                })
            })
            .collect();
        let failed: Vec<String> = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|(p, ok)| !ok && std::path::Path::new(p).exists())
            .map(|(p, _)| p)
            .collect();
        assert!(failed.is_empty(), "icon extraction failed for: {failed:?}");
    }

    #[test]
    fn reg_string_reads_explorer_folder_verb() {
        // A key present in every Windows: Explorer's "open" verb for folders
        // goes through the ExecuteFolder object.
        assert!(is_explorer_verb("Folder", "open"));
        assert_eq!(reg_string(r"Folder\shell\no-such-verb\command", None), None);
    }

    #[test]
    fn create_shortcut_round_trip() {
        init_com();
        let dir = std::env::temp_dir().join(format!("cratel_test_lnk_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.txt");
        fs::write(&target, b"hello").unwrap();
        let link = dir.join("link.lnk");

        create_shortcut(&target, &link).unwrap();

        assert!(link.exists());
        assert!(fs::metadata(&link).unwrap().len() > 0);
        // Compared resolved: %TEMP% may be a short 8.3 path (CI runners), and
        // Windows hands back the long one from the shortcut.
        assert_eq!(
            shortcut_path(&link).map(|p| fs::canonicalize(p).unwrap()),
            Some(fs::canonicalize(&target).unwrap())
        );
        assert_eq!(shortcut_path(&target), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_to_recycle_bin_removes_file() {
        let dir = std::env::temp_dir().join(format!("cratel_test_recycle_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("throwaway.txt");
        fs::write(&file, b"bye").unwrap();

        move_to_recycle_bin(&file).unwrap();

        assert!(!file.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
