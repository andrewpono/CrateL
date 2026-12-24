//! OS-specific code, chosen at compile time. Windows comes first for now; the
//! macOS/Linux modules are deliberate stubs so the rest of the app compiles
//! everywhere from the start.
#![allow(unused_imports, dead_code)]

#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "windows")]
pub use windows as current;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos as current;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux as current;
