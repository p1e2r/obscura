//! Windows: moving the camera from Windows' own camera driver (WPD) to WinUSB, and back.
//!
//! WPD adds several driver round trips to every live view frame, which makes live view lag. WinUSB
//! lets Obscura talk to the camera directly. The swap needs administrator rights, so the booth's
//! installer sets up a scheduled task ("Obscura camera driver") that runs as SYSTEM, and any user
//! may start it. This module only asks for it:
//!
//!   - camera found through WPD, swap wanted  -> request "winusb" and start the task
//!   - camera on WinUSB but Obscura can't open it for a long while -> request "restore" (back to
//!     Windows' driver, so the camera keeps working) and stop asking for WinUSB on this PC
//!
//! The task reads one word from `%ProgramData%\ObscuraDriver\request\mode.txt`.

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    pub const TASK: &str = "Obscura camera driver";

    fn base() -> PathBuf {
        PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()))
            .join("ObscuraDriver")
    }
    /// Set once Obscura gave up on WinUSB on this PC (kept across restarts).
    fn gave_up_file() -> PathBuf {
        base().join("request").join("keep-windows-driver.txt")
    }
    pub fn installed() -> bool {
        base().join("camera-driver.ps1").exists()
    }
    pub fn gave_up() -> bool {
        gave_up_file().exists()
    }

    fn run_task(mode: &str) -> bool {
        let dir = base().join("request");
        if std::fs::write(dir.join("mode.txt"), mode).is_err() {
            log::warn!("camera driver: cannot write {}", dir.display());
            return false;
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        match std::process::Command::new("schtasks")
            .args(["/run", "/tn", TASK])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(o) if o.status.success() => true,
            Ok(o) => {
                log::warn!(
                    "camera driver: schtasks: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                );
                false
            }
            Err(e) => {
                log::warn!("camera driver: schtasks: {e}");
                false
            }
        }
    }

    #[derive(Default)]
    pub struct Driver {
        last_request: Option<Instant>,
        /// first and latest failure to open a camera on WinUSB, in a row
        failing_since: Option<Instant>,
        fails: u32,
    }

    impl Driver {
        /// Connected. `link` is the transport description ("... (Windows driver)" for WPD).
        pub fn connected(&mut self, link: &str, want_winusb: bool) {
            self.failing_since = None;
            self.fails = 0;
            if !link.contains("(Windows driver)") || !want_winusb || gave_up() {
                return;
            }
            if !installed() {
                log::info!("camera uses Windows' driver; run Booth Setup to switch it to the faster WinUSB driver");
                return;
            }
            if self
                .last_request
                .map_or(false, |t| t.elapsed() < Duration::from_secs(600))
            {
                return;
            }
            self.last_request = Some(Instant::now());
            log::info!("camera uses Windows' driver (slower live view): switching it to WinUSB");
            run_task("winusb");
        }

        /// A connect attempt failed with something other than "no camera".
        pub fn open_failed(&mut self, err: &str) {
            if !installed() || gave_up() || !super::on_winusb() {
                return;
            }
            let since = *self.failing_since.get_or_insert_with(Instant::now);
            self.fails += 1;
            // ~2 s between attempts: a minute and a half of failures in a row
            if self.fails >= 30 && since.elapsed() > Duration::from_secs(90) {
                log::error!("camera on WinUSB but it can't be opened ({err}); going back to Windows' driver");
                let _ = std::fs::write(
                    gave_up_file(),
                    "Obscura could not use the camera on WinUSB on this PC\r\n",
                );
                run_task("restore");
                self.failing_since = None;
                self.fails = 0;
            }
        }
    }
}

#[cfg(windows)]
pub use imp::Driver;

/// True when a Canon camera is bound to WinUSB (listed by the USB transport but not by WPD).
#[cfg(windows)]
pub fn on_winusb() -> bool {
    let wpd = obscura::transport::wpd::list()
        .map(|l| !l.is_empty())
        .unwrap_or(false);
    !wpd && obscura::list_usb().map(|l| !l.is_empty()).unwrap_or(false)
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct Driver;
#[cfg(not(windows))]
impl Driver {
    pub fn connected(&mut self, _link: &str, _want_winusb: bool) {}
    pub fn open_failed(&mut self, _err: &str) {}
}
