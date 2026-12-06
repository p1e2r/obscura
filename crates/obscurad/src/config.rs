//! Settings for the service, stored as JSON next to the user's other app data.

use std::path::PathBuf;

use obscura::Options;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Connection {
    /// USB first; Wi-Fi if a camera address is set and USB finds nothing.
    Auto,
    Usb,
    Wifi,
    /// The built-in simulated camera.
    Simulator,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub connection: Connection,
    /// Camera IP for Wi-Fi ("Connect to EOS Utility" mode on the camera).
    pub wifi_host: String,
    /// Pick one camera by serial number when several are plugged in.
    pub usb_serial: String,
    /// HTTP address. 127.0.0.1 keeps it private to this PC.
    pub bind: String,
    /// 5513 is digiCamControl's port, so existing digiCamControl setups work unchanged.
    pub port: u16,
    /// Where captured photos are saved.
    pub photos_dir: PathBuf,
    /// Delete saved photos older than this many days (0 = keep forever).
    pub keep_days: u32,
    /// Live view frames per second (upper limit).
    pub live_view_fps: u32,
    /// Windows: "winusb" = move the camera to the faster WinUSB driver when an installer
    /// set that up (camera-driver.ps1 setup); "windows" = keep Windows' own camera driver.
    pub usb_driver: String,
    /// Page origins, besides localhost pages, that may use the HTTP API (e.g. a desktop app's own
    /// scheme). Exact, lower case.
    pub allowed_origins: Vec<String>,
    pub camera: Options,
}

/// The allowed origins a new or older config gets.
pub fn default_allowed_origins() -> Vec<String> {
    vec!["app://booth".into()]
}

impl Default for Config {
    fn default() -> Self {
        let photos = dirs::picture_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("Obscura");
        Config {
            connection: Connection::Auto,
            wifi_host: String::new(),
            usb_serial: String::new(),
            bind: "127.0.0.1".into(),
            port: 5513,
            photos_dir: photos,
            keep_days: 14,
            live_view_fps: 30,
            usb_driver: "winusb".into(),
            allowed_origins: default_allowed_origins(),
            camera: Options::default(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("obscura")
            .join("config.json")
    }

    pub fn load(path: &std::path::Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                log::warn!("{}: {e}; using defaults", path.display());
                Config::default()
            }),
            Err(_) => {
                let c = Config::default();
                c.save(path);
                c
            }
        }
    }

    pub fn save(&self, path: &std::path::Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(path, serde_json::to_string_pretty(self).unwrap_or_default())
        {
            log::warn!("cannot save {}: {e}", path.display());
        }
    }
}
