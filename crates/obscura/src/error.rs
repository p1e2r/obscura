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
