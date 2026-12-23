//! Screen brightness via the Linux sysfs backlight class
//! (`/sys/class/backlight/<device>/brightness`).
//!
//! On the Pi 7-inch DSI panel the device is `panel_backlight@0` with
//! `max_brightness` 31.  The stock udev rule gives the file to group
//! `video` with group write, so the GUI (run as the `puppy` user, in
//! `video`) can write it without any extra privileges.
//!
//! The device directory is injectable so the logic can be tested on a
//! fake sysfs tree.

use std::fs;
use std::path::{Path, PathBuf};

/// Where the kernel exposes the backlight devices
pub const SYSFS_BACKLIGHT: &str = "/sys/class/backlight";

/// A backlight device found in the backlight class
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklightDevice {
    /// The device directory, e.g. `/sys/class/backlight/panel_backlight@0`
    pub dir: PathBuf,
    /// Maximum raw brightness value (from `max_brightness`)
    pub max: u32,
}

impl BacklightDevice {
    /// Path of the writable brightness file
    pub fn brightness_path(&self) -> PathBuf {
        self.dir.join("brightness")
    }

    /// Current raw brightness value (from `brightness`), if readable
    pub fn raw(&self) -> Option<u32> {
        fs::read_to_string(self.brightness_path())
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
    }

    /// Current brightness as a percentage 0..=100
    pub fn percent(&self) -> Option<f32> {
        let raw = self.raw()?;
        if self.max == 0 {
            return None;
        }
        Some((raw as f32 / self.max as f32 * 100.0).clamp(0.0, 100.0))
    }

    /// Raw value for a percentage 1..=100.  Never returns 0: a zero
    /// brightness would turn the panel off and hide the GUI.
    pub fn raw_for_percent(&self, percent: f32) -> u32 {
        let pct = percent.clamp(1.0, 100.0);
        if self.max == 0 {
            return 1;
        }
        let raw = (pct / 100.0 * self.max as f32).round() as u32;
        raw.clamp(1, self.max.max(1))
    }

    /// Write a brightness percentage (clamped to 1..=100).  Returns the
    /// raw value written.
    pub fn set_percent(&self, percent: f32) -> std::io::Result<u32> {
        let raw = self.raw_for_percent(percent);
        fs::write(self.brightness_path(), format!("{raw}\n"))?;
        Ok(raw)
    }
}

/// Find the first backlight device under `sysfs_dir` (the real one is
/// [`SYSFS_BACKLIGHT`]).  Returns `None` when the machine has none.
pub fn find_backlight(sysfs_dir: &Path) -> Option<BacklightDevice> {
    let mut entries: Vec<PathBuf> = fs::read_dir(sysfs_dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("brightness").exists() && p.join("max_brightness").exists())
        .collect();
    // Deterministic choice if there is more than one device
    entries.sort();
    for dir in entries {
        let max = fs::read_to_string(dir.join("max_brightness"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if max > 0 {
            return Some(BacklightDevice { dir, max });
        }
    }
    None
}

/// Find the real backlight device on this machine
pub fn discover() -> Option<BacklightDevice> {
    find_backlight(Path::new(SYSFS_BACKLIGHT))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_backlight(name: &str, max: u32, current: u32) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("backlight-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dev = dir.join("panel_backlight@0");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("max_brightness"), format!("{max}\n")).unwrap();
        std::fs::write(dev.join("brightness"), format!("{current}\n")).unwrap();
        dir
    }

    #[test]
    fn find_and_read_backlight() {
        let sys = fake_backlight("read", 31, 15);
        let dev = find_backlight(&sys).expect("device found");
        assert_eq!(dev.max, 31);
        assert_eq!(dev.raw(), Some(15));
        let pct = dev.percent().unwrap();
        assert!((pct - 15.0 / 31.0 * 100.0).abs() < 0.01, "pct {pct}");
        let _ = std::fs::remove_dir_all(&sys);
    }

    #[test]
    fn no_devices_returns_none() {
        let sys = std::env::temp_dir().join(format!("backlight-test-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&sys);
        std::fs::create_dir_all(&sys).unwrap();
        assert_eq!(find_backlight(&sys), None);
        // A missing directory is also just None
        assert_eq!(find_backlight(&sys.join("does-not-exist")), None);
        let _ = std::fs::remove_dir_all(&sys);
    }

    #[test]
    fn set_percent_clamps_and_never_goes_black() {
        let sys = fake_backlight("set", 31, 15);
        let dev = find_backlight(&sys).unwrap();
        assert_eq!(dev.set_percent(50.0).unwrap(), 16);
        assert_eq!(dev.raw(), Some(16));
        // 0% is clamped to 1 (the panel must stay on)
        assert_eq!(dev.set_percent(0.0).unwrap(), 1);
        assert_eq!(dev.raw(), Some(1));
        // Over 100% is clamped to max
        assert_eq!(dev.set_percent(250.0).unwrap(), 31);
        assert_eq!(dev.raw(), Some(31));
        assert_eq!(dev.set_percent(-5.0).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&sys);
    }

    #[test]
    fn max_zero_device_is_skipped() {
        let sys = fake_backlight("zero", 0, 0);
        assert_eq!(find_backlight(&sys), None);
        let _ = std::fs::remove_dir_all(&sys);
    }
}
