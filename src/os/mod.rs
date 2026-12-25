//! Semua yang berbeda antar sistem operasi. Kedua modul menyediakan fungsi
//! dengan nama dan bentuk yang sama.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;
