//! Vulkan drivers Level doesn't use: on them, Android falls back to OpenGL ES (docs/PLAN.md §4.9).
//!
//! Each entry is a driver fault that breaks rendering in general. They come from Flutter's Impeller, which ships
//! Vulkan on Android at scale (`impeller/renderer/backend/vulkan/driver_info_vk.cc`, `IsKnownBadDriver`); the issues
//! behind them are cited with each. Impeller's other entries are left out because they're about features Level doesn't
//! use: Adreno 650 and older need framebuffer-fetch workarounds, and Mali-G72 on two MediaTek SoCs mis-draws external
//! textures and platform views. Drivers no list knows yet are caught by the crash canary instead.

/// A Vulkan adapter, as the denylist sees it: `VkPhysicalDeviceProperties`.
#[derive(Clone, Copy, Debug)]
pub struct VulkanDriver<'a> {
    /// PCI vendor id.
    pub vendor: u32,
    /// Device id.
    pub device: u32,
    /// `deviceName`.
    pub name: &'a str,
    /// `driverVersion`, encoded as the vendor chooses.
    pub driver_version: u32,
    /// `apiVersion`.
    pub api_version: u32,
}

/// Imagination Technologies (PowerVR).
const IMAGINATION: u32 = 0x1010;
const HUAWEI: u32 = 0x19E5;
const SAMSUNG: u32 = 0x144D;
/// The Pixel 10's GPU (PowerVR D-Series DXT), as Impeller identifies it.
const PIXEL_10: u32 = 0x7106_1212;
/// The Pixel 10's driver 25.1, the first that works (`driverVersion`).
const PIXEL_10_MIN_DRIVER: u32 = 6_794_074;

/// Why Level won't use this driver, when it's on the list.
pub fn denied(driver: &VulkanDriver<'_>) -> Option<&'static str> {
    match driver.vendor {
        IMAGINATION if driver.device == PIXEL_10 && driver.driver_version < PIXEL_10_MIN_DRIVER => {
            Some("Pixel 10 drivers before 25.1")
        }
        // flutter/flutter#160406, #160804, #160866, #160960, #161122.
        IMAGINATION if ["BXE", "BXM", "BXS", "BXT"].iter().any(|series| driver.name.contains(series)) => {
            Some("PowerVR B-Series GPUs (before the CXT)")
        }
        // flutter/flutter#156623.
        HUAWEI => Some("Huawei Maleoon GPUs"),
        // The first Xclipse GPUs: every one reports the same driver version, so Impeller tells them by their Vulkan
        // version (1.3 since). flutter/flutter#161334.
        SAMSUNG if vulkan_version(driver.api_version) < (1, 3) => Some("Samsung Xclipse GPUs before Vulkan 1.3"),
        _ => None,
    }
}

/// An `apiVersion`'s (major, minor).
fn vulkan_version(api_version: u32) -> (u32, u32) {
    ((api_version >> 22) & 0x7f, (api_version >> 12) & 0x3ff)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `VK_MAKE_API_VERSION(0, major, minor, 0)`.
    fn api(major: u32, minor: u32) -> u32 {
        (major << 22) | (minor << 12)
    }

    fn driver(vendor: u32, device: u32, name: &str, driver_version: u32, api_version: u32) -> VulkanDriver<'_> {
        VulkanDriver { vendor, device, name, driver_version, api_version }
    }

    #[test]
    fn known_bad_drivers_are_denied_and_their_neighbours_arent() {
        let denied = |d: VulkanDriver<'_>| denied(&d).is_some();
        // Pixel 10: until driver 25.1.
        assert!(denied(driver(IMAGINATION, PIXEL_10, "PowerVR D-Series DXT-48-1536", 6_794_073, api(1, 4))));
        assert!(!denied(driver(IMAGINATION, PIXEL_10, "PowerVR D-Series DXT-48-1536", 6_794_074, api(1, 4))));
        // PowerVR: the B-Series, not the C- or D-Series, nor the Rogue GPUs Impeller doesn't list.
        assert!(denied(driver(IMAGINATION, 0x3610_4110, "PowerVR B-Series BXM-8-256", 1, api(1, 1))));
        assert!(!denied(driver(IMAGINATION, 0x3610_4110, "PowerVR C-Series CXT-48-1536", 1, api(1, 3))));
        assert!(!denied(driver(IMAGINATION, 0x2261_4110, "PowerVR Rogue GE8320", 1, api(1, 1))));
        // Huawei: every Maleoon.
        assert!(denied(driver(HUAWEI, 1, "Maleoon 910", 1, api(1, 3))));
        // Samsung: Xclipse 920 reports Vulkan 1.1; later ones 1.3.
        assert!(denied(driver(SAMSUNG, 1, "Samsung Xclipse 920", 1, api(1, 1))));
        assert!(!denied(driver(SAMSUNG, 1, "Samsung Xclipse 940", 1, api(1, 3))));
        // Everyone else: Adreno and Mali included (Impeller's entries for them are about features Level doesn't use).
        assert!(!denied(driver(0x5143, 0x0640_0001, "Adreno (TM) 640", 1, api(1, 1))));
        assert!(!denied(driver(0x13B5, 0x7212_0000, "Mali-G72", 1, api(1, 1))));
        assert!(!denied(driver(0x10DE, 0x2520, "NVIDIA GeForce RTX 3070 Laptop GPU", 1, api(1, 4))));
    }
}
