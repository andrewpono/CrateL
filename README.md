# CrateL

A small, tabbed, no-installer launcher for Windows, written in Rust. Each tab holds shortcuts to programs, files, folders and web links; drop or paste items in, then open them with a click or from the keyboard.

<table>
  <tr>
    <td><img src="assets/screenshots/empty-tab.png" alt="CrateL, light theme, empty tab"></td>
    <td><img src="assets/screenshots/dark-theme.png" alt="CrateL, dark theme"></td>
  </tr>
</table>

## Features

- **Tabs are plain folders.** Each tab is a folder of ordinary `.lnk` / `.url` shortcuts under `%APPDATA%\CrateL\tabs`, so it can be backed up, synced or edited in Explorer.
- **Adding items:** drag and drop from Explorer, or paste (Ctrl+V). Cut, copy and paste also work between tabs and with Explorer. A pasted web address (or several, one per line) becomes a `.url` shortcut named after the site. Ctrl+Z undoes the last change, except a delete; deleted items and tabs are restored from the Recycle Bin.
- **Item menu:** Open, Open file location, Run as administrator, Cut, Copy, Copy path (the target's path or the web address), Rename (F2), Delete (Del, to the Recycle Bin), Properties.
- **Views:** icons in Small / Medium / Large or any size from a slider, or a list. Sort by name, date added, most used, or a custom order arranged by dragging.
- **Keyboard:** arrow keys, Enter, type-to-jump by name, Ctrl+F to filter the tab, Ctrl+T for a new tab, Ctrl+Tab / Ctrl+1…9 to switch tabs, Shift+F10 or the Menu key for the item menu.
- **System tray and a global hotkey** (Win+Alt+Space by default) to show or hide the window.
- **Appearance:** light, dark or system theme; built-in font or Segoe UI; sharp icons (fetched from Windows at the exact size) or smooth ones (scaled from the large icon). Icons are cached on disk, so tabs open instantly.
- **Persistence:** tabs, their order, each tab's view, icon size and sort, and the theme and other settings are saved as they change; the window size and position and the open tab are saved on close. All of it is restored on the next start. Settings are written atomically, so a crash mid-save can't corrupt them; if the file is damaged anyway, it is kept as a `.bad` copy and tabs missing from the settings are recovered from their folders.
- **Single instance:** launching CrateL again brings the running window forward.

<table>
  <tr>
    <td><img src="assets/screenshots/item-menu.png" alt="Item menu"></td>
    <td><img src="assets/screenshots/view-menu.png" alt="View menu"></td>
  </tr>
  <tr>
    <td><img src="assets/screenshots/settings-menu.png" alt="Settings menu"></td>
    <td><img src="assets/screenshots/sort-menu.png" alt="Sort menu"></td>
  </tr>
</table>

## Download

Each of the [Releases](../../releases) has a zip with `cratel.exe`. There is no installer: the exe runs from any folder and needs no runtime. Windows 10 or 11, x64.

The exe is not code-signed. On first run, SmartScreen may show "Windows protected your PC"; **More info → Run anyway** starts it. Where Controlled Folder Access is on, Windows treats an unsigned exe as untrusted and may block it from changing protected folders (Documents, Desktop, Favorites and others). CrateL itself writes only to its data folders (see [Data locations](#data-locations)), but a Windows dialog it opens, such as Properties, runs inside its process and can trigger the block. **Windows Security → Ransomware protection → Allow an app through Controlled folder access** stops those notices. An exe built from source gets no SmartScreen prompt, since it carries no download mark, but Controlled Folder Access treats it the same way.

## Platforms

Windows only for now. The macOS and Linux code paths are stubs that compile but do not work yet.

## Building

```powershell
cargo build --release
```

`scripts\release.ps1` builds the same way and packages `cratel.exe` with the license as `target\dist\cratel-v<version>-windows-x64.zip`, the zip a GitHub Release gets. Run it with `powershell -ExecutionPolicy Bypass -File scripts\release.ps1` (the default policy blocks local scripts).

Requires Rust (MSVC toolchain) and the Microsoft C++ build tools with the Windows SDK; Visual Studio itself is optional. Setup, including VS Code debugging, is described in [docs/SETUP-VSCODE.md](docs/SETUP-VSCODE.md). The major design choices are outlined in [docs/DESIGN.md](docs/DESIGN.md).

## Data locations

| What | Where |
|---|---|
| Settings | `%APPDATA%\CrateL\cratel_config.json` |
| Tabs (folders of shortcuts) | `%APPDATA%\CrateL\tabs` |
| Icon cache (safe to delete) | `%LOCALAPPDATA%\CrateL\icons` |

## Background

CrateL is inspired by the legacy A56 file manager and by [DeskL](https://github.com/polsoft-IT/DeskL), a launcher written in Python. The name: a crate is a box that holds things (and Rust's word for a package); the L stands for Launcher.

## License

[MIT](LICENSE)
