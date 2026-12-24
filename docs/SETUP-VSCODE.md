# Building and debugging CrateL in VS Code (Windows)

## 1. Rust

Install Rust with rustup and keep the default MSVC toolchain (`stable-x86_64-pc-windows-msvc`). The GNU toolchain has not been tried.

## 2. Microsoft C++ build tools

The MSVC target needs Microsoft's linker and the Windows SDK. The SDK also provides `rc.exe`, which `build.rs` uses to embed the app icon in the .exe. The full "Desktop development with C++" workload is not required. Two components are enough:

| Component (installer name) | ID |
|---|---|
| MSVC Build Tools for x64/x86 (Latest) | `Microsoft.VisualStudio.Component.VC.Tools.x86.x64` |
| Windows 11 SDK (any recent version) | e.g. `Microsoft.VisualStudio.Component.Windows11SDK.28000` |

### Option A: Visual Studio installed

In the Visual Studio Installer, choose Modify for Visual Studio 2026, open the Individual components tab and select the two components above.

### Option B: no Visual Studio

Install the standalone **Build Tools for Visual Studio 2026** (the same installer, without the IDE) with the same two components. To install from a terminal instead:

```powershell
winget install --id Microsoft.VisualStudio.BuildTools --override "--passive --wait --add Microsoft.VisualStudio.Component.VC.Tools.x86.x64 --add Microsoft.VisualStudio.Component.Windows11SDK.28000"
```

The winget command is untested. The package and component IDs were checked in December 2026.

### Several Visual Studio versions

Rust uses the newest installed Visual Studio, including Build Tools, that has the C++ tools. A link error such as `LNK1104: cannot open file 'msvcrt.lib'` usually means that install has the tools but no Windows SDK; the fix is to add the SDK to it. No toolset paths need pinning, and `vcvarsall.bat` is not needed.

### C runtime

`.cargo/config.toml` links the C runtime statically (`+crt-static`), so `cratel.exe` runs on a clean Windows without the Visual C++ Redistributable. `dumpbin /dependents target\release\cratel.exe` (from a Developer PowerShell) should list no `VCRUNTIME140.dll`.

## 3. VS Code

When the folder is opened, VS Code offers the extensions recommended in `.vscode/extensions.json`:
- **rust-analyzer**
- **CodeLLDB**: debugging with F5 (`.vscode/launch.json`).
- **Even Better TOML**

`.vscode/tasks.json` defines build, release build, run, test and clippy tasks. Ctrl+Shift+B runs the default build task.

## Notes

- **First build:** about 5 minutes. Later builds are incremental.
- **Restart rust-analyzer after changing the C++ tools** (Command Palette → "rust-analyzer: Restart server"). Its proc-macro helper processes keep the old proc-macro `.dll` files under `target\debug` loaded. The rebuild then fails with `LNK1104: cannot open file '…\target\debug\build\…\*.dll'`, and so does an F5 debug build, until the restart.
- **Single instance:** while CrateL is already running (for example a release build, or one minimized to the tray), an F5 launch brings that window forward and exits at once, so the debugger appears to do nothing. Quit the running copy first.
- **Locked .exe:** a running CrateL locks its .exe, so building into the same `target` folder fails. Quit it first, or build elsewhere with `cargo build --target-dir <folder>`.
- **Shared data:** debug builds read and write the same data as the installed app. Settings and tabs are in `%APPDATA%\CrateL` (`cratel_config.json` and `tabs`), and the icon cache is in `%LOCALAPPDATA%\CrateL\icons`. The window size, position, last tab and settings are saved on exit, so back up `cratel_config.json` before experimenting.
