//! The process that an app's window and processes are children of on Windows.
#![cfg_attr(all(windows, panic = "abort"), no_std)]
#![cfg_attr(all(windows, panic = "abort"), no_main)]
#![cfg_attr(not(all(windows, panic = "abort")), windows_subsystem = "windows")]

include!("../../../../../../../dsx/process/apps/group.rs");
