# CrateL design

The major design choices and the reasons for them. Details live in the module comments.

## Data: the file system is the database

- **A tab is a folder** under `%APPDATA%\CrateL\tabs\<id>`, and its entries are the files in it: `.lnk` / `.url` shortcuts, or any other file. The list is read live from the folder, so changes made in Explorer show up, and the data can be backed up, synced or edited without CrateL.
- **Anything dropped or pasted becomes a shortcut** unless it already is one, so the original stays where it is. A pasted web address becomes a `.url` file.
- **Settings** (tab names, order, per-tab view, theme, window placement) are one JSON file, `cratel_config.json`. Fields have serde defaults, and unknown fields are ignored, so older and newer files still load.
- **Per-tab metadata** (use counts and custom order) lives in `.cratel-meta.json` inside the tab folder, so it travels with the folder. It's best effort: losing it costs only counts or an order.
- **The icon cache** in `%LOCALAPPDATA%` holds only derived data and is safe to delete.

## Data safety

- **Atomic writes:** settings and metadata are written to a `.tmp` file, flushed, then renamed over the old file. A crash leaves the old file or the new one, never a mix.
- **A damaged settings file is never overwritten.** It's renamed to `cratel_config.bad-<time>.json` and CrateL starts with defaults. If the file can't be read or renamed, saving is disabled until restart. Tab folders that no tab points to come back as "Recovered" tabs.
- **Tab ids are checked** before they become paths: no separators, `..`, drive letters, device names or duplicates. Otherwise a crafted id could reach outside the tabs folder.
- **Failed saves are retried** every 5 s and reported once in the status bar.
- **Deletes go to the Recycle Bin.** Renames never overwrite an existing file, and moves pick a free name.
- **Undo (Ctrl+Z) covers the last 10 changes, except deletes.** Adding, renaming, moving and reordering entries, and renaming and reordering tabs, can be undone. Deleted entries and tabs can only be restored from the Recycle Bin. A restored entry reappears in its tab without its use count, and a restored tab folder comes back as a "Recovered" tab on the next start. An item too large for the Recycle Bin is deleted permanently, and Windows doesn't ask first.

## UI

- **egui (immediate mode) through eframe:** a single small native exe with no web runtime. State is plain Rust structs, redrawn each frame.
- **Menus are drawn by egui** and offer CrateL's own actions. The full native shell context menu (`IContextMenu`) is deliberately left out. Only Properties opens the native Windows dialog.
- **Status messages appear in a bottom bar**, which has room for any length, unlike the tab bar.
- **Renderer: wgpu rather than glow.** glow starts faster and gives a smaller exe, but needs a real OpenGL driver. On VMs and Remote Desktop without a GPU it fails, while wgpu falls back to the WARP software renderer.

## Icons

- **Icons come from the Windows shell**, so they match Explorer. The large icon comes from the "jumbo" (256 px) list. In Sharp mode the shell supplies each size directly, using hand-drawn variants where they exist. In Smooth mode CrateL shrinks the large icon itself, with area averaging.
- **Disk cache plus background refresh:** cached PNGs appear immediately. Four worker threads re-extract them and replace any that changed. Shell calls are serialized where parallel calls proved unreliable.
- **A `.url` takes the icon of its `IconFile`, or else of the default browser.** Asking the shell for the `.url` itself loads the Internet Shortcut handler. That handler touches the Favorites folder, which Controlled Folder Access blocks for an unsigned exe.

## Windows integration

- **Opening** uses `ShellExecuteEx` with no verb, which behaves like a double-click and respects a replacement file manager. A `.url` opens its address directly.
- **The clipboard uses `CF_HDROP`**, Explorer's own format, so cut, copy and paste work both ways between CrateL and Explorer. Ctrl+V is caught in a window subclass, because egui-winit drops it when the clipboard holds only files.
- **Single instance:** a per-session named mutex. A second launch broadcasts a registered "show" message to the first instance, then exits.
- **The tray icon and global hotkey** restore the window through Win32 calls in their event handlers, because a hidden egui window gets no frames.
- **No installer:** the C runtime is linked statically, so the exe runs on a clean Windows with no Visual C++ Redistributable. The release exe isn't code-signed.

## Portability

- **All OS calls go through `platform::current`**, which selects `windows.rs`, `macos.rs` or `linux.rs`. The macOS and Linux modules are stubs that compile, which keeps the rest of the code OS-neutral.

## Not done, on purpose

- The full native shell context menu.
- Links dropped straight from a browser. Browsers offer them as text or a virtual file, not a file path.
- Surfacing failed metadata writes after a successful file operation.
- An installer, an auto-updater, or any network access.
