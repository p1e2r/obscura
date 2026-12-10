//! # obscura
//!
//! Open-source control for Canon EOS cameras — built for the EOS R100 and R50 —
//! over USB or Wi-Fi, without the vendor SDK.
//!
//! ```no_run
//! use obscura::{Camera, Options};
//!
//! let mut cam = Camera::open_usb(None, Options::default())?;
//! cam.set("iso", "400")?;
//! cam.set("shutter", "1/125")?;
//! let frame = cam.live_view_frame()?;          // ~960x640 JPEG
//! let photo = cam.capture()?;                   // real shutter, full resolution
//! std::fs::write(&photo.name, &photo.data)?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod canon;
pub mod error;
pub mod ptp;
pub mod transport;

pub use canon::camera::{Camera, Options, Photo, PhotoSize, SaveTo, Setting};
pub use error::{Error, Result};
pub use transport::LinkKind;

/// Name of this computer (used to identify it to the camera over Wi-Fi).
pub fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_owned())
        })
        .unwrap_or_else(|| "obscura".into())
}

/// Cameras currently visible on USB (Linux, macOS; on Windows see `transport::wpd::list`).
#[cfg(all(feature = "usb", not(windows)))]
pub fn list_usb() -> Result<Vec<transport::usb::UsbCameraInfo>> {
    transport::usb::list()
}
