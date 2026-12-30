//! What a host's user knows a guest's apps by.
//!
//! - `programs` (Windows): a program of its own for each app, with the app's name and icon.
//!
//! `group.rs` is the program that an app's others are below, which a subsystem ships under a name of its own.

#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
#[path = "programs.mingw.rs"]
pub mod programs;
