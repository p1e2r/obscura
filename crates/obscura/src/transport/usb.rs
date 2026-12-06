//! PTP over USB (the "Still Image" class, bulk-only transport).
//!
//! Each transaction is: a command container on bulk OUT, an optional data
//! container in either direction, then a response container on bulk IN.
//! Container header: u32 length, u16 type (1 command, 2 data, 3 response,
//! 4 event), u16 code, u32 transaction id.

use std::time::Duration;

use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, Direction, In, Out, TransferError};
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

/// A camera found on the USB bus.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsbCameraInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: String,
    pub serial: String,
    pub location: String,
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
            product: d
                .product_string()
                .map(str::to_owned)
                .or_else(|| {
                    KNOWN_PIDS
                        .iter()
                        .find(|p| p.0 == d.product_id())
                        .map(|p| p.1.to_owned())
                })
                .unwrap_or_else(|| format!("Canon {:04x}", d.product_id())),
            serial: d.serial_number().unwrap_or("").to_owned(),
            location: location_of(&d),
        })
        .collect())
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
    _iface: Interface,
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
        let desc = format!("USB {}", info.product_string().unwrap_or("Canon camera"));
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
        let iface = iface.map_err(usb_open_error)?;

        let (mut ep_in_addr, mut ep_out_addr, mut max_packet) = (0x81u8, 0x02u8, 512usize);
        if let Some(alt) = iface.descriptor() {
            for ep in alt.endpoints() {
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
            _iface: iface,
            ep_in,
            ep_out,
            max_packet,
            next_tid: 1,
            desc,
        };
        t.drain();
        Ok(t)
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
    fn read_container(&mut self, timeout: Duration) -> Result<(u16, u16, Vec<u8>)> {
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
        let total = u32_at(&first, 0) as usize;
        let kind = u16_at(&first, 4);
        let code = u16_at(&first, 6);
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
        Ok((kind, code, payload))
    }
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
            let (kind, rcode, payload) = self.read_container(timeout)?;
            match kind {
                TYPE_DATA => received = payload,
                TYPE_RESPONSE => {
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
    let msg = format!(
        "{msg}. On Windows the camera needs the WinUSB driver: run obscurad --install-help, \
         or use Zadig to set 'Canon Digital Camera' to WinUSB"
    );
    #[cfg(target_os = "linux")]
    let msg = format!("{msg}. Check the udev rule (see README) or close other camera apps");
    #[cfg(target_os = "macos")]
    let msg = format!("{msg}. Quit Image Capture/Photos/EOS Utility, they grab the camera");
    Error::Usb(msg)
}
