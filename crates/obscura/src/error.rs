//! Error type shared by every layer of the library.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("no camera found: {0}")]
    NotFound(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("USB error: {0}")]
    Usb(String),
    #[error("the camera did not answer in time ({0})")]
    Timeout(&'static str),
    #[error("the camera was disconnected")]
    Disconnected,
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The camera answered with a PTP response code other than OK.
    #[error("camera refused {op}: {name} (0x{code:04X})", name = crate::ptp::response_name(*code))]
    Response { op: &'static str, code: u16 },
    #[error("the camera is busy")]
    Busy,
    #[error("the camera refused the connection ({0}); start pairing on the camera and try again")]
    PairingRejected(String),
    #[error("unknown setting '{0}'")]
    UnknownSetting(String),
    #[error("'{value}' is not a valid value for {setting}; valid: {valid}")]
    InvalidValue {
        setting: String,
        value: String,
        valid: String,
    },
    #[error("setting '{0}' cannot be changed right now (check the mode dial)")]
    ReadOnly(String),
    #[error("capture failed: {0}")]
    Capture(String),
    #[error("not supported: {0}")]
    Unsupported(String),
    /// Windows: the camera is bound to a driver Obscura can't open it through directly (it is
    /// neither on WinUSB nor visible through Windows' own camera driver).
    #[error("{}", wrong_driver_text(.0))]
    WrongDriver(String),
}

fn wrong_driver_text(driver: &str) -> String {
    let d = match driver.to_ascii_lowercase().as_str() {
        "" => "an unknown driver".to_owned(),
        "(missing)" => {
            return "Windows shows no device for the camera's still-image (PTP) interface (only its other functions): set the camera's USB connection to Computer, unplug it and plug it in again; if that does not help, put Windows' camera driver back on it".to_owned();
        }
        "(none)" => {
            return "the camera's still-image (PTP) interface has no driver in Windows (Device Manager: a yellow mark): put Windows' camera driver back on it, or install WinUSB for it".to_owned();
        }
        // (WUDFRd / WUDFWpdMtp: the service names Windows gives its camera (MTP) driver)
        w if w.starts_with("wudf") => {
            "Windows' own camera driver, which did not list it".to_owned()
        }
        "libusbk" | "libusb0" => format!("the {driver} driver (from Zadig)"),
        "usbccgp" => "Windows' composite USB driver only (its still-image interface was not found)"
            .to_owned(),
        _ => format!("the '{driver}' driver"),
    };
    format!("the camera is on {d}, which Obscura can't use: switch it to WinUSB or back to Windows' camera driver")
}

impl Error {
    /// True when the session is gone and the caller should reconnect.
    pub fn is_fatal(&self) -> bool {
        matches!(
            self,
            Error::Io(_) | Error::Usb(_) | Error::Disconnected | Error::Timeout(_)
        )
    }
}
