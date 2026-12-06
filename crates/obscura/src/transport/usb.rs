//! PTP over USB (the "Still Image" class, bulk-only transport).
//!
//! Each transaction is: a command container on bulk OUT, an optional data
//! container in either direction, then a response container on bulk IN.
//! Container header: u32 length, u16 type (1 command, 2 data, 3 response,
//! 4 event), u16 code, u32 transaction id.

use std::time::Duration;

use nusb::descriptors::TransferType;
use nusb::transfer::{
    Bulk, ControlIn, ControlOut, ControlType, Direction, In, Interrupt, Out, Recipient,
    TransferError,
};
use nusb::{Endpoint, Interface, MaybeFuture};

use super::{DataPhase, LinkKind, Transport};
use crate::error::{Error, Result};
use crate::ptp::{u16_at, u32_at, Response};

pub const CANON_VID: u16 = 0x04A9;
/// Known product ids. Any Canon device with a still-image interface is accepted too.
pub const KNOWN_PIDS: &[(u16, &str)] = &[
    (0x3312, "Canon EOS R100"),
    (0x330D, "Canon EOS R50"),
    (0x3320, "Canon EOS R50 V"),
];

const TYPE_COMMAND: u16 = 1;
const TYPE_DATA: u16 = 2;
const TYPE_RESPONSE: u16 = 3;
/// Bytes per bulk IN read. Large reads keep 20+ MB downloads fast.
const READ_CHUNK: usize = 1 << 20;
/// Still Image class requests (PIMA 15740 USB transport).
const REQ_DEVICE_RESET: u8 = 0x66;
const REQ_GET_DEVICE_STATUS: u8 = 0x67;
const RC_OK: u16 = 0x2001;

/// The last open in this run never got an answer from the camera: reset it straight away next time
/// (a camera that NAKs every command stays that way until it is reset).
static LAST_OPEN_STUCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A camera found on the USB bus.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsbCameraInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: String,
    pub serial: String,
    pub location: String,
    /// Windows: the driver Windows has bound to the camera ("WinUSB", "WUDFRd" = its own camera
    /// driver, "libusbK", ...); empty elsewhere.
    pub driver: String,
}

/// List Canon cameras that are plugged in and switched on.
pub fn list() -> Result<Vec<UsbCameraInfo>> {
    let devices = nusb::list_devices()
        .wait()
        .map_err(|e| Error::Usb(e.to_string()))?;
    Ok(devices
        .filter(|d| d.vendor_id() == CANON_VID && d.interfaces().any(|i| i.class() == 6))
        .map(|d| UsbCameraInfo {
            vendor_id: d.vendor_id(),
            product_id: d.product_id(),
            // (the USB product string is just "Canon Digital Camera": name it by product id first)
            product: crate::canon::models::usb_name(d.product_id())
                .or_else(|| {
                    KNOWN_PIDS
                        .iter()
                        .find(|p| p.0 == d.product_id())
                        .map(|p| p.1)
                })
                .map(str::to_owned)
                .or_else(|| d.product_string().map(str::to_owned))
                .unwrap_or_else(|| format!("Canon {:04x}", d.product_id())),
            serial: d.serial_number().unwrap_or("").to_owned(),
            location: location_of(&d),
            driver: driver_of(&d),
        })
        .collect())
}

fn driver_of(d: &nusb::DeviceInfo) -> String {
    #[cfg(windows)]
    {
        d.driver().unwrap_or("").to_owned()
    }
    #[cfg(not(windows))]
    {
        let _ = d;
        String::new()
    }
}

/// Windows: true when this driver lets Obscura use the camera over USB directly.
/// (usbccgp: a composite device, whose interfaces have drivers of their own: tried, and refused at
/// the claim if the camera's interface is not on WinUSB.)
pub fn usable_driver(driver: &str) -> bool {
    driver.is_empty()
        || driver.eq_ignore_ascii_case("winusb")
        || driver.eq_ignore_ascii_case("usbccgp")
}

fn location_of(d: &nusb::DeviceInfo) -> String {
    #[cfg(target_os = "linux")]
    {
        format!("bus {} dev {}", d.busnum(), d.device_address())
    }
    #[cfg(not(target_os = "linux"))]
    {
        format!("{:?}", d.id())
    }
}

pub struct UsbTransport {
    iface: Interface,
    iface_no: u8,
    /// the camera's event pipe (interrupt IN), only read to empty it when the camera is stuck
    ep_event: Option<u8>,
    ep_in: Endpoint<Bulk, In>,
    ep_out: Endpoint<Bulk, Out>,
    max_packet: usize,
    next_tid: u32,
    desc: String,
}

impl UsbTransport {
    /// Open the first Canon camera, or the one with this serial number.
    pub fn open(serial: Option<&str>) -> Result<UsbTransport> {
        let devices = nusb::list_devices()
            .wait()
            .map_err(|e| Error::Usb(e.to_string()))?;
        let info = devices
            .filter(|d| d.vendor_id() == CANON_VID && d.interfaces().any(|i| i.class() == 6))
            .find(|d| serial.is_none_or(|s| s.is_empty() || d.serial_number() == Some(s)))
            .ok_or_else(|| Error::NotFound("no Canon camera on USB (is it switched on?)".into()))?;
        let iface_no = info
            .interfaces()
            .find(|i| i.class() == 6)
            .map(|i| i.interface_number())
            .unwrap_or(0);
        // Windows: on any other driver than WinUSB the camera can't be opened here at all (Windows'
        // own camera driver is the other transport, wpd.rs). Say which driver it is, plainly.
        let driver = driver_of(&info);
        if !usable_driver(&driver) {
            return Err(Error::WrongDriver(driver));
        }
        let desc = format!("USB {}", info.product_string().unwrap_or("Canon camera"));
        // (on Windows the other way in is Windows' own driver: say which one this is)
        #[cfg(windows)]
        let desc = format!("{desc} (WinUSB)");
        let device = info.open().wait().map_err(usb_open_error)?;

        // Linux desktops often hand the camera to gvfs/gphoto; take it over.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let iface = device.detach_and_claim_interface(iface_no).wait();
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let iface = device.claim_interface(iface_no).wait();
        // macOS starts its own camera daemon whenever a camera is plugged in; stop it and retry.
        #[cfg(target_os = "macos")]
        let iface = iface.or_else(|_| {
            let _ = std::process::Command::new("killall")
                .args(["-9", "ptpcamerad", "PTPCamera"])
                .status();
            std::thread::sleep(Duration::from_millis(400));
            device.claim_interface(iface_no).wait()
        });
        let iface = iface.map_err(|e| {
            log::warn!("USB: claiming interface {iface_no} failed: {e}");
            #[cfg(windows)]
            if e.kind() == nusb::ErrorKind::Unsupported {
                return Error::WrongDriver(driver.clone());
            }
            usb_open_error(e)
        })?;
        // Windows: select alternate setting 0 again. SET_INTERFACE also puts the camera's bulk
        // endpoints back to a known state (data toggles), which a session through Windows' own
        // camera driver, or an attempt of ours that was cut off, can leave behind.
        #[cfg(windows)]
        if let Err(e) = iface.set_alt_setting(0).wait() {
            log::warn!("USB: selecting alternate setting 0 on interface {iface_no} failed: {e}");
        }

        let (mut ep_in_addr, mut ep_out_addr, mut max_packet) = (0x81u8, 0x02u8, 512usize);
        let mut ep_event = None;
        if let Some(alt) = iface.descriptor() {
            for ep in alt.endpoints() {
                if ep.transfer_type() == TransferType::Interrupt && ep.direction() == Direction::In
                {
                    ep_event = Some(ep.address());
                }
                if ep.transfer_type() == TransferType::Bulk {
                    match ep.direction() {
                        Direction::In => {
                            ep_in_addr = ep.address();
                            max_packet = ep.max_packet_size().max(64);
                        }
                        Direction::Out => ep_out_addr = ep.address(),
                    }
                }
            }
        }
        let ep_in = iface
            .endpoint::<Bulk, In>(ep_in_addr)
            .map_err(|e| Error::Usb(e.to_string()))?;
        let ep_out = iface
            .endpoint::<Bulk, Out>(ep_out_addr)
            .map_err(|e| Error::Usb(e.to_string()))?;
        log::info!("opened {desc} (interface {iface_no}, in 0x{ep_in_addr:02x}, out 0x{ep_out_addr:02x}, packet {max_packet})");
        let mut t = UsbTransport {
            iface,
            iface_no,
            ep_event,
            ep_in,
            ep_out,
            max_packet,
            next_tid: 1,
            desc,
        };
        // what the camera says about itself before the first command; a camera that is not "OK"
        // (or one that never answered last time) is reset first
        let status = t.device_status();
        match &status {
            Ok(code) => log::info!("USB: camera status 0x{code:04x}"),
            Err(e) => log::warn!("USB: reading the camera status failed: {e}"),
        }
        let stuck = LAST_OPEN_STUCK.swap(true, std::sync::atomic::Ordering::Relaxed);
        // (a camera that can't say its status is only reset on Windows, where that is the trouble)
        let not_ok = match &status {
            Ok(c) => *c != RC_OK,
            Err(_) => cfg!(windows),
        };
        if stuck || not_ok {
            log::warn!(
                "USB: resetting the camera's USB link first ({})",
                if stuck {
                    "it did not answer last time"
                } else {
                    "its status is not OK"
                }
            );
            t.reset_pipes();
        } else {
            // Windows: clear both pipes anyway (WinUSB keeps a halt or a half-done transfer of the
            // driver the camera had before)
            #[cfg(windows)]
            t.clear_halts();
            t.drain();
        }
        Ok(t)
    }

    /// Events the camera queued on its interrupt pipe that nobody read (Windows' driver gone).
    fn drain_events(&mut self) {
        let Some(addr) = self.ep_event else { return };
        let mut ep = match self.iface.endpoint::<Interrupt, In>(addr) {
            Ok(ep) => ep,
            Err(e) => {
                log::debug!("USB: event endpoint 0x{addr:02x}: {e}");
                return;
            }
        };
        let size = ep.max_packet_size().max(64);
        let mut n = 0;
        for _ in 0..16 {
            let c = ep.transfer_blocking(ep.allocate(size), Duration::from_millis(40));
            if c.status.is_err() || c.actual_len == 0 {
                break;
            }
            n += 1;
        }
        if n > 0 {
            log::info!("USB: dropped {n} old camera events");
        }
    }

    /// GET_DEVICE_STATUS: the camera's own state (0x2001 = OK, 0x2019 = busy, ...).
    fn device_status(&self) -> std::result::Result<u16, String> {
        let r = self
            .iface
            .control_in(
                ControlIn {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: REQ_GET_DEVICE_STATUS,
                    value: 0,
                    index: self.iface_no as u16,
                    length: 20,
                },
                Duration::from_secs(2),
            )
            .wait()
            .map_err(|e| format!("{e:?}"))?;
        if r.len() < 4 {
            return Err(format!("short answer ({} bytes)", r.len()));
        }
        Ok(u16_at(&r, 2))
    }

    fn clear_halts(&mut self) -> (bool, bool) {
        let i = self.ep_in.clear_halt().wait();
        let o = self.ep_out.clear_halt().wait();
        if let Err(e) = &i {
            log::warn!(
                "USB: clearing endpoint 0x{:02x} failed: {e}",
                self.ep_in.endpoint_address()
            );
        }
        if let Err(e) = &o {
            log::warn!(
                "USB: clearing endpoint 0x{:02x} failed: {e}",
                self.ep_out.endpoint_address()
            );
        }
        (i.is_ok(), o.is_ok())
    }

    /// Throw away anything a previous program left in the pipe.
    fn drain(&mut self) {
        for _ in 0..4 {
            let buf = self.ep_in.allocate(READ_CHUNK);
            let c = self.ep_in.transfer_blocking(buf, Duration::from_millis(60));
            if c.status.is_err() || c.actual_len == 0 {
                break;
            }
            log::debug!("drained {} stale bytes", c.actual_len);
        }
    }

    fn write(&mut self, bytes: &[u8], timeout: Duration) -> Result<()> {
        let mut buf = self.ep_out.allocate(bytes.len());
        buf.extend_from_slice(bytes);
        let c = self.ep_out.transfer_blocking(buf, timeout);
        if let Err(e) = c.status {
            log::warn!(
                "USB: writing {} bytes to endpoint 0x{:02x} failed after {} bytes: {e:?} (op 0x{:04x})",
                bytes.len(),
                self.ep_out.endpoint_address(),
                c.actual_len,
                if bytes.len() >= 8 { u16_at(bytes, 6) } else { 0 }
            );
            if e == TransferError::Stall {
                let _ = self.ep_out.clear_halt().wait();
            }
        }
        map_status(c.status, "write")?;
        // A transfer that is an exact multiple of the packet size needs a
        // zero-length packet so the camera knows it ended.
        if !bytes.is_empty() && bytes.len().is_multiple_of(self.max_packet) {
            let z = self.ep_out.allocate(0);
            map_status(self.ep_out.transfer_blocking(z, timeout).status, "write")?;
        }
        Ok(())
    }

    fn read_chunk(&mut self, timeout: Duration) -> Result<Vec<u8>> {
        let buf = self.ep_in.allocate(READ_CHUNK);
        let c = self.ep_in.transfer_blocking(buf, timeout);
        if let Err(e) = c.status {
            log::debug!(
                "USB: reading endpoint 0x{:02x} failed: {e:?}",
                self.ep_in.endpoint_address()
            );
            if e == TransferError::Stall {
                let _ = self.ep_in.clear_halt().wait();
            }
            return Err(map_err(e, "read"));
        }
        let mut v = c.buffer.into_vec();
        v.truncate(c.actual_len);
        Ok(v)
    }

    /// Read one whole container (header + payload), skipping zero-length packets.
    fn read_container(&mut self, timeout: Duration) -> Result<(u16, u16, u32, Vec<u8>)> {
        let mut first = Vec::new();
        for _ in 0..3 {
            first = self.read_chunk(timeout)?;
            if !first.is_empty() {
                break;
            }
        }
        if first.len() < 12 {
            return Err(Error::Protocol(format!(
                "short USB container ({} bytes)",
                first.len()
            )));
        }
        let (total, kind, code, tid) = header(&first);
        let mut payload = Vec::with_capacity(total.saturating_sub(12).min(256 << 20));
        payload.extend_from_slice(&first[12..first.len().min(total.max(12))]);
        // Some firmware reports 0xFFFFFFFF for very large objects; read until a short packet then.
        let unknown_len = total == 0xFFFF_FFFF;
        let mut last_len = first.len();
        while unknown_len || payload.len() + 12 < total {
            if unknown_len && last_len % self.max_packet != 0 {
                break;
            }
            let more = self.read_chunk(timeout)?;
            last_len = more.len();
            if more.is_empty() {
                break;
            }
            payload.extend_from_slice(&more);
        }
        if !unknown_len {
            payload.truncate(total - 12);
        }
        Ok((kind, code, tid, payload))
    }

    /// The PTP-over-USB way out of a stuck camera (the Still Image class "Device Reset" request),
    /// then both pipes cleared and emptied. A camera that another driver (Windows' own) left in
    /// the middle of a transaction answers nothing until this.
    fn reset_pipes(&mut self) -> bool {
        let reset = self
            .iface
            .control_out(
                ControlOut {
                    control_type: ControlType::Class,
                    recipient: Recipient::Interface,
                    request: REQ_DEVICE_RESET,
                    value: 0,
                    index: self.iface_no as u16,
                    data: &[],
                },
                Duration::from_secs(2),
            )
            .wait();
        if let Err(e) = &reset {
            log::warn!("USB: Device Reset request failed: {e:?}");
        }
        let (halt_in, halt_out) = self.clear_halts();
        // the camera says when it is ready again
        let t0 = std::time::Instant::now();
        let mut status = self.device_status();
        while !matches!(status, Ok(RC_OK)) && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(200));
            status = self.device_status();
        }
        log::info!(
            "USB reset: device reset {}, clear in {}, clear out {}, status {}",
            if reset.is_ok() { "ok" } else { "failed" },
            if halt_in { "ok" } else { "failed" },
            if halt_out { "ok" } else { "failed" },
            match &status {
                Ok(c) => format!("0x{c:04x}"),
                Err(e) => e.clone(),
            }
        );
        self.drain();
        self.drain_events();
        self.next_tid = 1;
        reset.is_ok() || halt_in || halt_out
    }
}

/// A container header: (total length, type, code, transaction id).
fn header(b: &[u8]) -> (usize, u16, u16, u32) {
    (
        u32_at(b, 0) as usize,
        u16_at(b, 4),
        u16_at(b, 6),
        u32_at(b, 8),
    )
}

/// A data or response container from an earlier transaction (one that timed out on our side and
/// answered late): taking it as this one's answer would leave every later answer one behind.
fn stale(kind: u16, got_tid: u32, want_tid: u32) -> bool {
    (kind == TYPE_DATA || kind == TYPE_RESPONSE) && got_tid != want_tid && got_tid != 0
}

impl Transport for UsbTransport {
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        timeout: Duration,
    ) -> Result<Response> {
        let tid = self.next_tid;
        self.next_tid = self.next_tid.wrapping_add(1).max(1);

        let mut cmd = Vec::with_capacity(12 + params.len() * 4);
        cmd.extend_from_slice(&((12 + params.len() * 4) as u32).to_le_bytes());
        cmd.extend_from_slice(&TYPE_COMMAND.to_le_bytes());
        cmd.extend_from_slice(&code.to_le_bytes());
        cmd.extend_from_slice(&tid.to_le_bytes());
        for p in params.iter().take(5) {
            cmd.extend_from_slice(&p.to_le_bytes());
        }
        self.write(&cmd, timeout)?;

        if let DataPhase::Out(bytes) = data {
            let mut d = Vec::with_capacity(12 + bytes.len());
            d.extend_from_slice(&((12 + bytes.len()) as u32).to_le_bytes());
            d.extend_from_slice(&TYPE_DATA.to_le_bytes());
            d.extend_from_slice(&code.to_le_bytes());
            d.extend_from_slice(&tid.to_le_bytes());
            d.extend_from_slice(bytes);
            self.write(&d, timeout)?;
        }

        let mut received = Vec::new();
        loop {
            let (kind, rcode, rtid, payload) = self.read_container(timeout)?;
            if stale(kind, rtid, tid) {
                log::debug!("dropping a late USB container (transaction {rtid}, now {tid})");
                continue;
            }
            match kind {
                TYPE_DATA => received = payload,
                TYPE_RESPONSE => {
                    LAST_OPEN_STUCK.store(false, std::sync::atomic::Ordering::Relaxed);
                    let params = payload
                        .chunks_exact(4)
                        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    return Ok(Response {
                        code: rcode,
                        params,
                        data: received,
                    });
                }
                other => log::debug!("ignoring USB container type {other}"),
            }
        }
    }

    fn describe(&self) -> String {
        self.desc.clone()
    }
    fn kind(&self) -> LinkKind {
        LinkKind::Usb
    }
    fn reset_transaction_id(&mut self) {
        self.next_tid = 1;
    }
    fn recover(&mut self) -> bool {
        self.reset_pipes()
    }
}

fn map_status(s: std::result::Result<(), TransferError>, what: &'static str) -> Result<()> {
    s.map_err(|e| map_err(e, what))
}

fn map_err(e: TransferError, what: &'static str) -> Error {
    match e {
        TransferError::Cancelled => Error::Timeout(what),
        TransferError::Disconnected => Error::Disconnected,
        other => Error::Usb(format!("{what}: {other}")),
    }
}

fn usb_open_error(e: nusb::Error) -> Error {
    let msg = e.to_string();
    #[cfg(windows)]
    let msg = format!("{msg} (the camera needs the WinUSB driver for this way in)");
    #[cfg(target_os = "linux")]
    let msg = format!("{msg}. Check the udev rule (see README) or close other camera apps");
    #[cfg(target_os = "macos")]
    let msg = format!("{msg}. Quit Image Capture/Photos/EOS Utility, they grab the camera");
    Error::Usb(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_header() {
        let mut b = vec![0u8; 12];
        b[0..4].copy_from_slice(&16u32.to_le_bytes());
        b[4..6].copy_from_slice(&TYPE_RESPONSE.to_le_bytes());
        b[6..8].copy_from_slice(&0x2001u16.to_le_bytes());
        b[8..12].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(header(&b), (16, TYPE_RESPONSE, 0x2001, 7));
    }

    #[test]
    fn late_answers_are_dropped() {
        assert!(stale(TYPE_RESPONSE, 3, 4));
        assert!(stale(TYPE_DATA, 3, 4));
        assert!(!stale(TYPE_RESPONSE, 4, 4));
        // events and containers without a transaction id are never "late"
        assert!(!stale(4, 3, 4));
        assert!(!stale(TYPE_RESPONSE, 0, 4));
    }
}
