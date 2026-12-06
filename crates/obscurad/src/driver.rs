//! Windows: moving the camera from Windows' own camera driver (WPD) to WinUSB, and back.
//!
//! WPD adds several driver round trips to every live view frame, which makes live view lag. WinUSB
//! lets Obscura talk to the camera directly. The swap needs administrator rights, so an app's
//! installer sets up a scheduled task ("Obscura camera driver") that runs as SYSTEM, and any user
//! may start it. This module only asks for it:
//!
//!   - camera found through WPD, swap wanted  -> request "winusb" and start the task
//!   - camera on WinUSB but Obscura can't open it for a long while, or every connection dies
//!     straight away -> request "restore" (back to Windows' driver, so the camera keeps working)
//!     and stop asking for WinUSB on this PC
//!   - the switch was asked for a few times and the camera still comes back on Windows' driver
//!     -> stop asking (each try restarts the camera, which must not happen every few minutes
//!     in the middle of a guest's session)
//!   - "keep Windows' driver" chosen in the settings but the camera is on WinUSB (the task also
//!     runs at logon) -> request "restore" once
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
    /// What the keep file says when it is there because of the settings (not a failure): taken
    /// away again when the settings ask for WinUSB.
    const CHOSEN: &str = "chosen in the Obscura settings";
    fn give_up(why: &str) {
        let _ = std::fs::write(gave_up_file(), format!("{why}\r\n"));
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

    /// Switch requests after which the camera is still on Windows' driver: give up.
    const MAX_SWITCH_REQUESTS: u32 = 3;

    #[derive(Default)]
    pub struct Driver {
        last_request: Option<Instant>,
        /// switches to WinUSB asked for by this run of Obscura
        requests: u32,
        restore_asked: bool,
        /// first and latest failure to open a camera on WinUSB, in a row
        failing_since: Option<Instant>,
        fails: u32,
        /// connections on WinUSB in a row that died within seconds
        short_sessions: u32,
        last_restore: Option<Instant>,
        told_not_installed: bool,
    }

    impl Driver {
        /// Back to Windows' driver for good (until someone deletes the keep file); asked again
        /// at most every 10 minutes while the camera is still stuck on WinUSB.
        fn restore(&mut self, why: &str) {
            if !gave_up() {
                give_up(why);
            }
            if self
                .last_restore
                .is_some_and(|t| t.elapsed() < Duration::from_secs(600))
            {
                return;
            }
            self.last_restore = Some(Instant::now());
            if run_task("restore") {
                log::warn!("asked Windows to give the camera back to its own camera driver");
            } else {
                log::error!("could not ask Windows to give the camera back to its own driver (the \"{TASK}\" task is missing or refused): run camera-driver.ps1 restore -Keep as administrator, or set the switch up again (camera-driver.ps1 setup)");
            }
        }

        /// Connected. `link` is the transport description ("... (Windows driver)" for WPD).
        pub fn connected(&mut self, link: &str, want_winusb: bool) {
            self.failing_since = None;
            self.fails = 0;
            let on_wpd = link.contains("(Windows driver)");
            if !installed() {
                if on_wpd && want_winusb {
                    log::info!("camera uses Windows' driver; run camera-driver.ps1 setup as administrator to switch it to the faster WinUSB driver");
                }
                return;
            }
            if want_winusb {
                // the settings asked for Windows' driver before, and now for WinUSB again
                if std::fs::read_to_string(gave_up_file()).is_ok_and(|s| s.contains(CHOSEN)) {
                    let _ = std::fs::remove_file(gave_up_file());
                }
            } else {
                if !on_wpd && !self.restore_asked {
                    self.restore_asked = true;
                    log::info!("camera is on WinUSB but the settings ask for Windows' driver: switching it back");
                    give_up(CHOSEN);
                    run_task("restore");
                }
                return;
            }
            if !on_wpd || gave_up() {
                return;
            }
            if self
                .last_request
                .is_some_and(|t| t.elapsed() < Duration::from_secs(600))
            {
                return;
            }
            if self.requests >= MAX_SWITCH_REQUESTS {
                log::warn!("the camera is still on Windows' driver after {} switches to WinUSB; keeping Windows' driver", self.requests);
                give_up("the switch to WinUSB did not take on this PC");
                return;
            }
            self.last_request = Some(Instant::now());
            self.requests += 1;
            log::info!("camera uses Windows' driver (slower live view): switching it to WinUSB");
            run_task("winusb");
        }

        /// The camera was lost after `connected_for`. Connections on WinUSB that keep dying
        /// within seconds mean WinUSB does not work with this camera/PC.
        pub fn lost(&mut self, link: &str, connected_for: Duration) {
            if link.contains("(Windows driver)") || !installed() {
                return;
            }
            if connected_for > Duration::from_secs(30) {
                self.short_sessions = 0;
                return;
            }
            self.short_sessions += 1;
            if self.short_sessions >= 6 {
                self.short_sessions = 0;
                log::error!("the camera keeps dropping on WinUSB; going back to Windows' driver");
                self.restore(
                    "Obscura could not use the camera on WinUSB on this PC (it kept dropping)",
                );
            }
        }

        /// A connect attempt failed with something other than "no camera".
        pub fn open_failed(&mut self, e: &obscura::Error) {
            // a driver Obscura can't use at all (libusbK / libusb0 from Zadig), or none on the camera's
            // interface: straight back
            // (only those: Windows' own camera driver reports as WUDFRd or WUDFWpdMtp, and a
            // camera on it that Windows did not list yet must not count as "can't use WinUSB")
            let foreign = matches!(e, obscura::Error::WrongDriver(d)
                if d.eq_ignore_ascii_case("libusbk") || d.eq_ignore_ascii_case("libusb0")
                    || d == obscura::transport::usb::NO_DRIVER
                    || d == obscura::transport::usb::MISSING);
            // only what says the driver can't be used: a camera that answers "busy" or refuses
            // remote mode (in a menu, playback) works fine, it is just not ready yet
            if !foreign
                && !matches!(
                    e,
                    obscura::Error::Usb(_)
                        | obscura::Error::Timeout(_)
                        | obscura::Error::Protocol(_)
                )
            {
                return;
            }
            let err = e.to_string();
            // (also after giving up before: a restore that was lost or failed is asked for again)
            if !foreign && !super::on_winusb() {
                return;
            }
            let since = *self.failing_since.get_or_insert_with(Instant::now);
            self.fails += 1;
            // ~2 s between attempts: a minute and a half of failures in a row (a foreign driver: 3)
            let due = if foreign {
                self.fails >= 3
            } else {
                self.fails >= 30 && since.elapsed() > Duration::from_secs(90)
            };
            if !due {
                return;
            }
            self.failing_since = None;
            self.fails = 0;
            if !installed() {
                if !self.told_not_installed {
                    self.told_not_installed = true;
                    log::error!("the camera can't be used ({err}), and the camera driver switch is not set up on this PC, so Obscura can't put it back on Windows' driver by itself: run camera-driver.ps1 restore -Keep as administrator (or camera-driver.ps1 setup)");
                }
                return;
            }
            log::error!(
                "the camera can't be used on this driver ({err}); going back to Windows' driver"
            );
            self.restore("Obscura could not use the camera on WinUSB on this PC");
        }
    }
}

#[cfg(windows)]
pub use imp::Driver;

/// True when a Canon camera is bound to WinUSB (the driver Windows reports for it).
#[cfg(windows)]
pub fn on_winusb() -> bool {
    obscura::list_usb()
        .map(|l| l.iter().any(|c| c.driver.eq_ignore_ascii_case("winusb")))
        .unwrap_or(false)
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct Driver;
#[cfg(not(windows))]
impl Driver {
    pub fn connected(&mut self, _link: &str, _want_winusb: bool) {}
    pub fn lost(&mut self, _link: &str, _connected_for: std::time::Duration) {}
    pub fn open_failed(&mut self, _e: &obscura::Error) {}
}
