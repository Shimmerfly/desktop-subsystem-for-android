//! What an app's files are called, with what says that they are DSA's. The core decides the rest
//! ([`dsx_apps::programs::names`]).

pub use dsx_apps::programs::names::{folder_name, program_name, shown_name};

/// Whose the programs are, in their file names.
pub const MARK: &str = "DSA";

/// What the desktop calls the program of the file name `name`, also one of an earlier release's.
pub fn without_mark(name: &str) -> &str {
    dsx_apps::programs::names::without_mark(MARK, name)
}
