//! The Linux kernel's bootconfig: `key = "value"` lines appended to the initrd.
//!
//! The kernel finds them by a trailer at the very end of the initrd and shows them in
//! `/proc/bootconfig`, which, unlike the command line, the guest's policy keeps from apps.
//! That is how the host hands the guest's control daemon the boot's secret.

use std::path::Path;

use crate::addon_disk::{self, Addon, AttachedAddons};
use crate::host_facts::HostFacts;
use crate::settings::SettingsStore;
use crate::system_settings::UserLanguages;

/// The kernel command line word that makes the kernel read the bootconfig.
pub const CMDLINE_FLAG: &str = "bootconfig";

const MAGIC: &[u8] = b"#BOOTCONFIG\n";
const ALIGN: usize = 4;

/// The bootconfig text of one boot of `user`'s Android, which every host builds the same way:
/// what the add-on disk carries (`attached` is what the boot attaches of it, and how the guest
/// mounts it), the ARM
/// translator (the package the user installed, else the default one of the image in
/// `image_dir`) while the user's setting is on, the Google apps and Widevine the user installed
/// while their images are on the add-on disk, the memory the computer is installed with (read from
/// `facts` at each start), and the languages of the user's system, which
/// `user_languages` reads as the start is made. When they cannot be read, Android starts in the
/// languages it has, and the log says why.
pub fn for_boot(
    store: &dyn SettingsStore,
    user: &str,
    image_dir: Option<&Path>,
    attached: &AttachedAddons,
    facts: &dyn HostFacts,
    user_languages: &dyn UserLanguages,
) -> String {
    let in_languages = user_languages.read().unwrap_or_else(|why| {
        eprintln!(
            "{user}: the languages of the user's system cannot be read, so Android starts in \
             those it has: {why}"
        );
        Vec::new()
    });
    let addons = &attached.addons[..];
    let images = addon_disk::bootconfig(addons).to_string()
        + &crate::arm_translation::bootconfig_for(store, user, image_dir, addons)
        + &crate::gapps::bootconfig_for(store, user, addons)
        + &crate::widevine::bootconfig_for(store, user, addons);
    let images = match attached.mapped {
        true => addon_disk::mapped_bootconfig(&images),
        false => images,
    };
    images
        + &crate::host_memory::bootconfig(
            facts
                .installed_memory_kb()
                .or_else(|| facts.physical_memory_kb()),
        )
        + &languages(&in_languages)
}

/// The add-ons whose images the bootconfig `text` ([`for_boot`]) has the guest mount.
pub fn addons_in(text: &str) -> Vec<Addon> {
    [
        (Addon::Gapps, crate::gapps::IMAGE_KEY),
        (Addon::ArmTranslation, crate::arm_translation::IMAGE_KEY),
        (Addon::Widevine, crate::widevine::IMAGE_KEY),
    ]
    .into_iter()
    .filter(|(_, key)| {
        text.lines().any(|line| {
            line.strip_prefix("androidboot.dsa.")
                .and_then(|line| line.strip_prefix(key))
                .is_some_and(|rest| rest.starts_with(" = "))
        })
    })
    .map(|(addon, _)| addon)
    .collect()
}

/// The bootconfig lines that start Android in `languages`, its user's system languages as
/// [`SystemSettings::guest_languages`](crate::system_settings::SystemSettings::guest_languages)
/// makes them: the whole list, and the first one by itself, which the guest's first processes
/// start in. Nothing when there are none, and Android then keeps the languages it has.
pub fn languages(languages: &[String]) -> String {
    match languages.first() {
        Some(first) => format!(
            "androidboot.dsa.locales = \"{}\"\nandroidboot.dsa.locale = \"{first}\"\n",
            languages.join(",")
        ),
        None => String::new(),
    }
}

/// `initrd` followed by `text` as bootconfig: the text, NUL-terminated and padded with NULs
/// to a multiple of four bytes, its size and checksum (little-endian 32-bit), and the magic.
pub fn append(initrd: &[u8], text: &str) -> Vec<u8> {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    data.resize(data.len().div_ceil(ALIGN) * ALIGN, 0);
    let checksum = data
        .iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(byte as u32));
    let mut out = Vec::with_capacity(initrd.len() + data.len() + 8 + MAGIC.len());
    out.extend_from_slice(initrd);
    out.extend_from_slice(&data);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(MAGIC);
    out
}
