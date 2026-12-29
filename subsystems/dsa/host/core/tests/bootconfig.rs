//! Handing the guest kernel a bootconfig appended to its initrd.

use dsa_host_core::bootconfig::{append, CMDLINE_FLAG};
use dsa_protocol::auth::{bootconfig_entry, secret_from_bootconfig, BootSecret};

/// Reads the trailer the kernel looks for at the end of the initrd, the way the kernel
/// does: magic, then the checksum and the size before it, then the data before those.
fn kernel_reads(initrd: &[u8]) -> Option<(usize, String)> {
    let magic = b"#BOOTCONFIG\n";
    let end = initrd.len().checked_sub(magic.len())?;
    if &initrd[end..] != magic {
        return None;
    }
    let size = u32::from_le_bytes(initrd[end - 8..end - 4].try_into().unwrap()) as usize;
    let checksum = u32::from_le_bytes(initrd[end - 4..end].try_into().unwrap());
    let start = end - 8 - size;
    let data = &initrd[start..end - 8];
    let sum = data.iter().fold(0u32, |sum, &b| sum.wrapping_add(b as u32));
    assert_eq!(sum, checksum, "checksum");
    assert_eq!(size % 4, 0, "the data is padded to 4 bytes");
    let text = std::str::from_utf8(data).unwrap().trim_end_matches('\0');
    Some((start, text.to_string()))
}

#[test]
fn pr6_the_secret_reaches_the_guest_kernel_as_bootconfig() {
    let initrd = b"\x1f\x8b compressed ramdisk".to_vec();
    let secret = BootSecret::from_bytes([0xab; 32]);
    let with_config = append(&initrd, &bootconfig_entry(&secret));

    let (start, text) = kernel_reads(&with_config).expect("a bootconfig trailer");
    // The ramdisk itself is untouched, so the kernel unpacks the same files.
    assert_eq!(start, initrd.len());
    assert_eq!(&with_config[..start], &initrd[..]);
    // What the guest later reads back from /proc/bootconfig.
    assert_eq!(secret_from_bootconfig(&text), Some(secret));
    // The kernel only reads a bootconfig when its command line asks for one.
    assert_eq!(CMDLINE_FLAG, "bootconfig");
}

#[test]
fn pr6_padding_keeps_the_trailer_aligned_for_any_length() {
    for extra in 0..8 {
        let text = format!("dsa.x = \"{}\"\n", "y".repeat(extra));
        let (_, read) = kernel_reads(&append(b"rd", &text)).expect("a trailer");
        assert_eq!(read, text);
    }
}

#[test]
fn fr32_a_boots_bootconfig_has_no_add_ons_when_none_are_attached_and_no_memory_nobody_can_read() {
    use dsa_host_core::addon_disk::AttachedAddons;
    use dsa_host_core::bootconfig::for_boot;
    use dsa_host_core::settings::MemorySettings;
    let text = for_boot(
        &MemorySettings::default(),
        "user",
        None,
        &AttachedAddons::default(),
        &Facts(None, None),
        &InKorean,
    );
    assert!(!text.contains("androidboot.dsa.addon_disk"), "{text}");
    assert!(!text.contains("ddr_size"), "{text}");
}

#[test]
fn fr32_a_boots_bootconfig_names_the_memory_the_computer_is_installed_with() {
    use dsa_host_core::addon_disk::AttachedAddons;
    use dsa_host_core::bootconfig::for_boot;
    use dsa_host_core::settings::MemorySettings;
    let store = MemorySettings::default();
    let text = |facts: Facts| {
        for_boot(
            &store,
            "user",
            None,
            &AttachedAddons::default(),
            &facts,
            &InKorean,
        )
    };
    let installed = text(Facts(Some(33_043_084), Some(32 * 1024 * 1024)));
    assert!(
        installed.contains("androidboot.ddr_size = \"32GB\"\n"),
        "{installed}"
    );
    // Without that figure, the memory the system can use says the same to the nearest GiB.
    let total = text(Facts(Some(33_043_084), None));
    assert!(
        total.contains("androidboot.ddr_size = \"32GB\"\n"),
        "{total}"
    );
}

#[test]
fn fr32_a_boot_that_maps_the_add_on_disk_mounts_each_image_from_its_own_partition() {
    use dsa_host_core::addon_disk::{Addon, AttachedAddons};
    use dsa_host_core::android_settings::AndroidSettings;
    use dsa_host_core::arm_translation::Package;
    use dsa_host_core::bootconfig::{addons_in, for_boot};
    use dsa_host_core::settings::MemorySettings;
    let store = MemorySettings::default();
    let package = Package {
        name: "Translator".into(),
        version: "1".into(),
        library: "libberberis_arm64.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: String::new(),
    };
    store.set_arm_translation("user", Some(&package)).unwrap();
    let text = |mapped| {
        for_boot(
            &store,
            "user",
            None,
            &AttachedAddons {
                addons: vec![Addon::ArmTranslation],
                mapped,
            },
            &Facts(None, None),
            &InKorean,
        )
    };
    for (mapped, place) in [(true, "dax"), (false, "disk")] {
        let text = text(mapped);
        assert!(
            text.starts_with("androidboot.dsa.addon_disk = \"on\"\n"),
            "{text}"
        );
        let image = format!("androidboot.dsa.arm_translation_image = \"{place}\"\n");
        assert!(text.contains(&image), "{text}");
        assert_eq!(addons_in(&text), [Addon::ArmTranslation]);
    }
    // The disk is attached, and no record says to use what is on it.
    store.set_arm_translation("user", None).unwrap();
    assert!(addons_in(&text(true)).is_empty());
}

/// A user whose system is in Korean.
struct InKorean;

impl dsa_host_core::system_settings::UserLanguages for InKorean {
    fn read(&self) -> Result<Vec<String>, String> {
        Ok(vec!["ko-KR-u-fw-sun-hc-h12".into()])
    }
}

#[test]
fn fr30_a_start_reads_the_users_languages_and_goes_on_when_it_cannot() {
    use dsa_host_core::addon_disk::AttachedAddons;
    use dsa_host_core::bootconfig::for_boot;
    use dsa_host_core::settings::MemorySettings;
    use dsa_host_core::system_settings::UserLanguages;
    struct Unreadable;
    impl UserLanguages for Unreadable {
        fn read(&self) -> Result<Vec<String>, String> {
            Err("the user is not signed in".into())
        }
    }
    let boot = |languages: &dyn UserLanguages| {
        let (store, facts) = (MemorySettings::default(), Facts(None, None));
        for_boot(
            &store,
            "user",
            None,
            &AttachedAddons::default(),
            &facts,
            languages,
        )
    };
    assert!(
        boot(&InKorean).contains("androidboot.dsa.locales = \"ko-KR-u-fw-sun-hc-h12\"\n"),
        "{}",
        boot(&InKorean)
    );
    assert!(!boot(&Unreadable).contains("androidboot.dsa.locale"));
}

/// A host that reads its memory both ways.
struct Facts(Option<u64>, Option<u64>);

impl dsa_host_core::host_facts::HostFacts for Facts {
    fn physical_memory_kb(&self) -> Option<u64> {
        self.0
    }

    fn installed_memory_kb(&self) -> Option<u64> {
        self.1
    }
}

#[test]
fn fr17_the_bootconfig_still_ends_an_initrd_with_the_identity_file() {
    let overlay = dsa_host_core::device_identity::ramdisk_overlay("ro.product.model=My tablet\n");
    let initrd = b"\x1f\x8b gzip of seven".to_vec();
    let combined = dsa_host_core::device_identity::append_overlay(&initrd, &overlay);
    // The bootconfig still ends the initrd, where the kernel looks for it.
    let booted = append(&combined, "androidboot.example = \"1\"");
    assert!(booted.ends_with(b"#BOOTCONFIG\n"));
    assert_eq!(&booted[..combined.len()], &combined[..]);
}

#[test]
fn fr30_a_boot_carries_the_languages_and_nothing_when_there_are_none() {
    use dsa_host_core::bootconfig::languages;
    let tags = [
        "ko-KR-u-fw-sun-hc-h12".to_string(),
        "en-US-u-fw-sun-hc-h12-rg-krzzzz".to_string(),
    ];
    assert_eq!(
        languages(&tags),
        "androidboot.dsa.locales = \"ko-KR-u-fw-sun-hc-h12,en-US-u-fw-sun-hc-h12-rg-krzzzz\"\n\
         androidboot.dsa.locale = \"ko-KR-u-fw-sun-hc-h12\"\n"
    );
    assert_eq!(languages(&[]), "");
}
