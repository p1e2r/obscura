//! Transports carry PTP transactions to the camera: USB, Wi-Fi (PTP/IP) or
//! the built-in simulator.

use std::time::Duration;

use crate::error::Result;
use crate::ptp::Response;

pub mod ptpip;
#[cfg(feature = "sim")]
pub mod sim;
#[cfg(all(feature = "usb", not(windows)))]
pub mod usb;
#[cfg(windows)]
pub mod wpd;
pub mod wpd_ptp;

/// Direction of the optional data phase of a transaction.
#[derive(Debug, Clone, Copy)]
pub enum DataPhase<'a> {
    None,
    /// The camera sends data to us.
    In,
    /// We send this data to the camera.
    Out(&'a [u8]),
}

/// One link to a camera. Implementations number the transactions themselves.
pub trait Transport: Send {
    /// Run one PTP operation and return the camera's response.
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        timeout: Duration,
    ) -> Result<Response>;

    /// Human readable link description, e.g. "USB 2-1.4" or "Wi-Fi 192.168.1.20".
    fn describe(&self) -> String;

    /// Which kind of link this is.
    fn kind(&self) -> LinkKind;

    /// Reset the transaction counter after a new session is opened.
    fn reset_transaction_id(&mut self) {}

    /// Try to get a link that stopped answering going again (USB: the Still Image class reset).
    /// False when there is nothing to try.
    fn recover(&mut self) -> bool {
        false
    }

    /// True when something below us (the Windows camera driver) already
    /// opened the PTP session, so we must not open or close it ourselves.
    fn owns_session(&self) -> bool {
        false
    }

    /// Bytes per GetPartialObject when a photo is downloaded.
    fn download_chunk(&self) -> u32 {
        1 << 20
    }

    /// Pause between GetEvent polls while a photo is awaited: first and longest, in ms.
    fn event_poll_ms(&self) -> (u64, u64) {
        (20, 100)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Usb,
    Wifi,
    Simulator,
}

impl std::fmt::Display for LinkKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LinkKind::Usb => "USB",
            LinkKind::Wifi => "Wi-Fi",
            LinkKind::Simulator => "Simulator",
        })
    }
}
