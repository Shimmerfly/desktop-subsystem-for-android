//! DSA's profile in the computer's terminal program: core's Android profile
//! ([`dsa_host_core::terminal::android_profile`]) written by the shared core's fragment
//! writer ([`dsa_host_core::terminal::host`]) in DSA's fragment folder.
//!
//! It follows the image store ([`follow`]): written when the service starts, so an
//! installation (which starts it) adds it, and again where the store records an image of
//! another Android version. An image installed from a folder is recorded by a process of its
//! own (`dsa-hostd install-image`), which follows its store the same way. An uninstallation
//! removes the folder (`dsa-hostd remove-terminal-profiles`).
//!
//! Only an installed DSA writes it ([`is_installed`]). The folder is every user's and nothing
//! but an uninstallation empties it, so a program run from a build folder, beside an installed
//! DSA or without one, would leave its own command there.

use std::path::Path;

use dsa_host_core::terminal::{android_profile, host, PRODUCT};
use dsa_host_core::update::store::ImageStore;
use dsa_host_windows_base::paths::install_folder;

/// The profiles' picture, which the installer puts beside the programs. Windows Terminal says that
/// it takes a picture file, and says nothing of the icon inside a program.
pub const ICON: &str = "dsa.ico";

/// Whether `program` is one of an installed DSA: it is in the program folder that setup recorded.
pub fn is_installed(program: &Path, recorded: Option<&Path>) -> bool {
    let plain = |folder: &Path| {
        let text = folder.to_string_lossy().to_lowercase();
        text.trim_end_matches(['\\', '/']).to_string()
    };
    match (program.parent(), recorded) {
        (Some(folder), Some(recorded)) => plain(folder) == plain(recorded),
        _ => false,
    }
}

/// Writes the profile of the Android of version `major`, which opens the shell with the
/// `dsa.exe` beside this program and shows the [`ICON`] beside it. A program of no installed DSA
/// writes nothing.
pub fn write(major: Option<u32>) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !is_installed(&exe, install_folder().as_deref()) {
        return Ok(());
    }
    let beside = |name: &str| exe.with_file_name(name).display().to_string();
    let profile = android_profile(&beside("dsa.exe"), &beside(ICON), "%USERPROFILE%", major);
    host::write(PRODUCT, std::slice::from_ref(&profile))
}

/// Writes the profile of the Android `store` has, now and at each change of its version.
pub fn follow(store: &ImageStore) {
    if let Err(why) = store.follow_installed_android(write_or_log) {
        eprintln!("terminal profiles: the Android version could not be read ({why})");
    }
}

/// [`write`], with a failure in the log: the profile is never why Android does not start.
pub fn write_or_log(major: Option<u32>) {
    if let Err(why) = write(major) {
        eprintln!("terminal profiles: could not write them ({why})");
    }
}

/// Removes DSA's profiles.
pub fn remove() -> Result<(), String> {
    host::remove(PRODUCT)
}

#[cfg(test)]
mod tests {
    use super::{is_installed, ICON};
    use std::path::Path;

    #[test]
    fn fr46_only_an_installed_dsa_registers_its_profile() {
        let installed = Path::new(r"C:\Program Files\DSA\");
        let service = Path::new(r"C:\Program Files\DSA\dsa-hostd.exe");
        let build = Path::new(r"D:\src\dsa\target\release\dsa-hostd.exe");
        assert!(is_installed(service, Some(installed)));
        // Windows' paths differ in no letter's case.
        assert!(is_installed(
            service,
            Some(Path::new(r"c:\program files\dsa"))
        ));
        assert!(!is_installed(build, Some(installed)));
        // A computer without an installed DSA.
        assert!(!is_installed(build, None));
    }

    #[test]
    fn fr46_the_installer_puts_the_profiles_picture_beside_the_programs() {
        let package = include_str!("../installer/dsa.wxs").replace("\r\n", "\n");
        let file = format!(r#"<File Id="DsaIcon" Source="$(SourceDir)\{ICON}" KeyPath="yes" />"#);
        let folder = package
            .split("<ComponentGroup ")
            .find(|group| group.contains(&file))
            .expect("the package has no such file");
        assert!(folder.starts_with(r#"Id="Service" Directory="INSTALLFOLDER">"#));
        let build = include_str!("../installer/build.ps1");
        assert!(build.contains(&format!(r#"(Join-Path $stage "{ICON}")"#)));
        // The picture itself: an icon file's header, for several sizes.
        let icon = include_bytes!("../installer/setup-ui/assets/logo.ico");
        assert_eq!(icon[..4], [0, 0, 1, 0]);
        assert!(icon[4] > 1);
    }
}
