//! PTP over Windows' own camera driver: Canon's EOS operations carried through the
//! "MTP extension" commands of Windows Portable Devices (WPD), with no driver change.
//!
//! The WPD side is behind the small [`MtpExt`] trait (one method per WPD MTP extension
//! command), so the framing here is the same on every platform and is tested with a fake
//! device; `wpd.rs` has the real one (IPortableDevice::SendCommand).
//!
//! Two ways of using the driver:
//! - [`Mode::Fast`] ("wpd-ptp fast"): reads sized to the data the driver announces (or to the
//!   size this operation had last time), big read blocks, photos downloaded in big pieces and
//!   tight event polling while a photo is awaited;
//! - [`Mode::Classic`] ("wpd classic"): exactly how Obscura 0.2 used the driver (1 MiB reads,
//!   1 MiB download pieces), kept as the fallback and for comparing (`OBSCURA_WPD_PTP=0`).

use std::collections::HashMap;
use std::time::Duration;

use super::{DataPhase, LinkKind, Transport};
use crate::error::{Error, Result};
use crate::ptp::{op, Response};

/// Read and write block of the classic way (and the fallback when a bigger read fails).
pub const CLASSIC_BLOCK: u32 = 1 << 20;
/// Biggest read block of the fast way (changeable with `OBSCURA_WPD_READ_KB`).
pub const FAST_BLOCK: u32 = 4 << 20;
/// Smallest first read of the fast way when the driver does not say how much is coming.
const MIN_GUESS: u32 = 64 << 10;
/// Photo download piece (one GetPartialObject) of the fast way: a whole S1 JPEG in one go.
pub const FAST_DOWNLOAD_CHUNK: u32 = 8 << 20;

/// Canon operations the fast way needs the driver to pass through.
pub const NEEDED_OPCODES: [u16; 4] = [
    op::EOS_SET_REMOTE_MODE,
    op::EOS_SET_EVENT_MODE,
    op::EOS_GET_EVENT,
    op::EOS_GET_VIEWFINDER_DATA,
];

/// What the driver answers to "execute a command with data to read".
#[derive(Debug, Clone, Default)]
pub struct ReadStart {
    /// Transfer context to hand back to read/end.
    pub context: String,
    /// Bytes the camera is going to send, 0 when the driver does not say.
    pub total: u64,
    /// The driver's own idea of a good read size, 0 when it does not say.
    pub optimal: u32,
}

/// The Windows Portable Devices MTP extension commands (WPD_COMMAND_MTP_EXT_*).
pub trait MtpExt: Send {
    /// GET_SUPPORTED_VENDOR_OPCODES.
    fn vendor_opcodes(&mut self) -> Result<Vec<u16>>;
    /// EXECUTE_COMMAND_WITHOUT_DATA_PHASE: response code and parameters.
    fn execute(&mut self, code: u16, params: &[u32]) -> Result<(u16, Vec<u32>)>;
    /// EXECUTE_COMMAND_WITH_DATA_TO_READ.
    fn execute_read(&mut self, code: u16, params: &[u32]) -> Result<ReadStart>;
    /// READ_DATA: up to `want` bytes, appended to `out`; returns how many came.
    fn read(&mut self, context: &str, want: u32, out: &mut Vec<u8>) -> Result<u32>;
    /// EXECUTE_COMMAND_WITH_DATA_TO_WRITE: the transfer context.
    fn execute_write(&mut self, code: u16, params: &[u32], total: u64) -> Result<String>;
    /// WRITE_DATA.
    fn write(&mut self, context: &str, data: &[u8]) -> Result<()>;
    /// END_DATA_TRANSFER: response code and parameters.
    fn end(&mut self, context: &str) -> Result<(u16, Vec<u32>)>;
    /// Device name for messages.
    fn name(&self) -> String;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Fast,
    Classic,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Fast => "wpd-ptp fast",
            Mode::Classic => "wpd classic",
        }
    }
}

/// Pick the way for this device: fast unless `OBSCURA_WPD_PTP=0` (`env`) says no or the driver
/// does not list the Canon operations it needs. Returns the mode and why.
pub fn choose_mode<D: MtpExt>(dev: &mut D, env: Option<&str>) -> (Mode, String) {
    if matches!(
        env.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no" | "classic")
    ) {
        return (Mode::Classic, "OBSCURA_WPD_PTP=0".into());
    }
    match dev.vendor_opcodes() {
        Ok(ops) => {
            let missing: Vec<String> = NEEDED_OPCODES
                .iter()
                .filter(|c| !ops.contains(c))
                .map(|c| format!("0x{c:04X}"))
                .collect();
            let release =
                ops.contains(&op::EOS_REMOTE_RELEASE_ON) || ops.contains(&op::EOS_REMOTE_RELEASE);
            if !missing.is_empty() {
                (
                    Mode::Classic,
                    format!("the driver does not list {}", missing.join(", ")),
                )
            } else if !release {
                (
                    Mode::Classic,
                    "the driver does not list a remote release operation".into(),
                )
            } else {
                (
                    Mode::Fast,
                    format!("the driver passes {} Canon operations through", ops.len()),
                )
            }
        }
        Err(e) => (Mode::Classic, format!("no vendor operation list ({e})")),
    }
}

/// Operations that are safe to run again after a failed read (they change nothing).
fn repeatable(code: u16) -> bool {
    matches!(
        code,
        op::GET_DEVICE_INFO
            | op::GET_OBJECT_INFO
            | op::GET_OBJECT
            | op::GET_PARTIAL_OBJECT
            | op::EOS_GET_PARTIAL_OBJECT
            | op::EOS_GET_VIEWFINDER_DATA
            | op::EOS_GET_DEVICE_INFO_EX
    )
}

pub struct WpdPtpTransport<D: MtpExt> {
    dev: D,
    mode: Mode,
    /// Biggest read block (fast way); drops to [`CLASSIC_BLOCK`] if the driver refuses bigger.
    block: u32,
    /// Bytes the last data phase of each operation had (fast way: the size of the first read).
    last_size: HashMap<u16, u32>,
    optimal_logged: bool,
}

impl<D: MtpExt> WpdPtpTransport<D> {
    pub fn new(dev: D, mode: Mode) -> Self {
        let block = std::env::var("OBSCURA_WPD_READ_KB")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|kb| (kb.clamp(64, 64 << 10)) << 10)
            .unwrap_or(FAST_BLOCK);
        WpdPtpTransport {
            dev,
            mode,
            block,
            last_size: HashMap::new(),
            optimal_logged: false,
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn device(&self) -> &D {
        &self.dev
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.dev
    }

    /// First read of a data phase.
    fn first_want(&self, code: u16, total: u64) -> u32 {
        match self.mode {
            Mode::Classic => {
                if total > 0 {
                    total.min(CLASSIC_BLOCK as u64) as u32
                } else {
                    CLASSIC_BLOCK
                }
            }
            Mode::Fast => {
                if total > 0 {
                    total.min(self.block as u64) as u32
                } else {
                    // as big as last time plus a margin (a live view frame grows and shrinks
                    // with the scene), so one read takes it all without sending the driver a
                    // megabyte of empty buffer per frame
                    let last = self.last_size.get(&code).copied().unwrap_or(0);
                    let guess = last.saturating_add(last / 4).saturating_add(16 << 10);
                    let guess = guess.div_ceil(64 << 10) * (64 << 10);
                    guess.clamp(MIN_GUESS, self.block)
                }
            }
        }
    }

    /// The data phase from the camera. On a failed read: what came so far and the error.
    fn read_data(&mut self, code: u16, rs: &ReadStart) -> (Vec<u8>, Option<Error>) {
        let total = rs.total;
        let cap = if total > 0 {
            total.min(256 << 20) as usize
        } else if self.mode == Mode::Fast {
            self.first_want(code, 0) as usize
        } else {
            0
        };
        let mut out = Vec::with_capacity(cap);
        let mut want = self.first_want(code, total);
        loop {
            let n = match self.dev.read(&rs.context, want, &mut out) {
                Ok(n) => n,
                Err(e) => return (out, Some(e)),
            };
            if n == 0 {
                break;
            }
            match self.mode {
                Mode::Classic => {
                    if (total > 0 && out.len() as u64 >= total) || n < want {
                        break;
                    }
                    want = if total > 0 {
                        ((total - out.len() as u64) as u32).min(CLASSIC_BLOCK)
                    } else {
                        CLASSIC_BLOCK
                    };
                }
                Mode::Fast => {
                    if total > 0 {
                        if out.len() as u64 >= total {
                            break;
                        }
                        want = ((total - out.len() as u64) as u32).min(self.block);
                    } else {
                        if n < want {
                            break;
                        }
                        // the guess was too small: the rest in big blocks
                        want = self.block;
                    }
                }
            }
        }
        (out, None)
    }

    fn read_transaction(&mut self, code: u16, params: &[u32]) -> Result<Response> {
        let rs = self.dev.execute_read(code, params)?;
        if !self.optimal_logged && rs.optimal > 0 {
            self.optimal_logged = true;
            log::info!(
                "Windows camera driver: optimal transfer size {} KB",
                rs.optimal / 1024
            );
        }
        let big_block = self.mode == Mode::Fast && self.block > CLASSIC_BLOCK;
        let (data, err) = self.read_data(code, &rs);
        let (rcode, rparams) = self.dev.end(&rs.context)?;
        if let Some(e) = err {
            if matches!(e, Error::Disconnected) {
                return Err(e);
            }
            if big_block {
                log::warn!(
                    "Windows camera driver: read of {} KB failed ({e}); using 1 MB reads from now on",
                    self.block / 1024
                );
                self.block = CLASSIC_BLOCK;
                if data.is_empty() && repeatable(code) {
                    return self.read_transaction(code, params);
                }
            } else if data.is_empty() {
                log::debug!("WPD read for 0x{code:04x}: {e}");
            }
        }
        if rcode == crate::ptp::rc::OK && !data.is_empty() {
            self.last_size.insert(code, data.len() as u32);
        }
        Ok(Response {
            code: rcode,
            params: rparams,
            data,
        })
    }

    fn write_transaction(&mut self, code: u16, params: &[u32], bytes: &[u8]) -> Result<Response> {
        let ctx = self.dev.execute_write(code, params, bytes.len() as u64)?;
        for chunk in bytes.chunks(CLASSIC_BLOCK as usize) {
            self.dev.write(&ctx, chunk)?;
        }
        let (rcode, rparams) = self.dev.end(&ctx)?;
        Ok(Response {
            code: rcode,
            params: rparams,
            data: Vec::new(),
        })
    }
}

impl<D: MtpExt> Transport for WpdPtpTransport<D> {
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        _timeout: Duration,
    ) -> Result<Response> {
        match data {
            DataPhase::None => {
                let (rcode, rparams) = self.dev.execute(code, params)?;
                Ok(Response {
                    code: rcode,
                    params: rparams,
                    data: Vec::new(),
                })
            }
            DataPhase::In => self.read_transaction(code, params),
            DataPhase::Out(bytes) => self.write_transaction(code, params, bytes),
        }
    }

    fn describe(&self) -> String {
        match self.mode {
            Mode::Fast => format!("USB {} (Windows driver, fast)", self.dev.name()),
            Mode::Classic => format!("USB {} (Windows driver)", self.dev.name()),
        }
    }

    fn kind(&self) -> LinkKind {
        LinkKind::Usb
    }

    fn owns_session(&self) -> bool {
        true
    }

    fn download_chunk(&self) -> u32 {
        match self.mode {
            Mode::Fast => FAST_DOWNLOAD_CHUNK,
            Mode::Classic => CLASSIC_BLOCK,
        }
    }

    fn event_poll_ms(&self) -> (u64, u64) {
        match self.mode {
            // each GetEvent through the driver already takes a few ms
            Mode::Fast => (5, 25),
            Mode::Classic => (20, 100),
        }
    }
}
