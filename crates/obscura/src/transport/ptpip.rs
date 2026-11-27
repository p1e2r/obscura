//! PTP/IP (CIPA DC-005): PTP over two TCP connections on port 15740.
//! This is what the R100 speaks in its "Connect to EOS Utility" Wi-Fi mode.
//!
//! Packet: u32 length, u32 type, payload. The command connection carries
//! requests, data and responses; the event connection carries events and
//! ping/pong keep-alives.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::{DataPhase, LinkKind, Transport};
use crate::error::{Error, Result};
use crate::ptp::{u16_at, u32_at, u64_at, Response};

pub const PORT: u16 = 15740;

const INIT_COMMAND_REQUEST: u32 = 1;
const INIT_COMMAND_ACK: u32 = 2;
const INIT_EVENT_REQUEST: u32 = 3;
const INIT_EVENT_ACK: u32 = 4;
const INIT_FAIL: u32 = 5;
const CMD_REQUEST: u32 = 6;
const CMD_RESPONSE: u32 = 7;
const EVENT: u32 = 8;
const START_DATA: u32 = 9;
const DATA: u32 = 10;
const END_DATA: u32 = 12;
const PING: u32 = 13;
const PONG: u32 = 14;

const DATA_BLOCK: usize = 64 * 1024;

pub struct PtpIpTransport {
    cmd: TcpStream,
    next_tid: u32,
    camera_name: String,
    addr: SocketAddr,
    stop_events: Arc<AtomicBool>,
}

impl PtpIpTransport {
    /// Connect to a camera at `host` (IP or name, optional ":port").
    /// `guid` identifies this PC; keep it stable so the camera remembers the pairing.
    pub fn connect(host: &str, guid: [u8; 16], host_name: &str) -> Result<PtpIpTransport> {
        let target = if host.contains(':') {
            host.to_owned()
        } else {
            format!("{host}:{PORT}")
        };
        let addr = target
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| Error::NotFound(format!("cannot resolve {host}")))?;

        let mut cmd = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        cmd.set_nodelay(true)?;
        cmd.set_read_timeout(Some(Duration::from_secs(30)))?;

        // Init_Command_Request: GUID, host name (UTF-16, NUL), protocol version 1.0
        let mut p = Vec::new();
        p.extend_from_slice(&guid);
        for u in host_name.encode_utf16().chain(std::iter::once(0)) {
            p.extend_from_slice(&u.to_le_bytes());
        }
        p.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        write_packet(&mut cmd, INIT_COMMAND_REQUEST, &p)?;

        // The first time, the camera shows a pairing prompt; give the user time to press OK.
        cmd.set_read_timeout(Some(Duration::from_secs(90)))?;
        let (t, ack) = read_packet(&mut cmd)?;
        cmd.set_read_timeout(Some(Duration::from_secs(30)))?;
        match t {
            INIT_COMMAND_ACK => {}
            INIT_FAIL => {
                return Err(Error::PairingRejected(format!(
                    "reason 0x{:x}",
                    u32_at(&ack, 0)
                )))
            }
            other => {
                return Err(Error::Protocol(format!(
                    "unexpected PTP/IP packet {other} during init"
                )))
            }
        }
        let conn_no = u32_at(&ack, 0);
        let camera_name = utf16z(&ack[20.min(ack.len())..]);

        let mut ev = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        ev.set_nodelay(true)?;
        ev.set_read_timeout(Some(Duration::from_secs(10)))?;
        write_packet(&mut ev, INIT_EVENT_REQUEST, &conn_no.to_le_bytes())?;
        let (t, _) = read_packet(&mut ev)?;
        if t != INIT_EVENT_ACK {
            return Err(Error::PairingRejected(format!(
                "event channel refused ({t})"
            )));
        }

        // Answer pings on the event channel so the camera keeps the link up.
        // Canon EOS reports changes through GetEvent polling, so the event
        // packets themselves are only logged.
        let stop = Arc::new(AtomicBool::new(false));
        {
            let stop = stop.clone();
            ev.set_read_timeout(Some(Duration::from_millis(500)))?;
            std::thread::Builder::new()
                .name("ptpip-events".into())
                .spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match read_packet(&mut ev) {
                            Ok((PING, _)) => {
                                let _ = write_packet(&mut ev, PONG, &[]);
                            }
                            Ok((EVENT, d)) => log::trace!("PTP/IP event 0x{:04x}", u16_at(&d, 0)),
                            Ok(_) => {}
                            Err(Error::Io(e))
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                                ) => {}
                            Err(_) => break,
                        }
                    }
                })
                .ok();
        }

        log::info!("PTP/IP connected to {camera_name} at {addr}");
        Ok(PtpIpTransport {
            cmd,
            next_tid: 1,
            camera_name,
            addr,
            stop_events: stop,
        })
    }
}

impl Drop for PtpIpTransport {
    fn drop(&mut self) {
        self.stop_events.store(true, Ordering::Relaxed);
        let _ = self.cmd.shutdown(std::net::Shutdown::Both);
    }
}

impl Transport for PtpIpTransport {
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        timeout: Duration,
    ) -> Result<Response> {
        let tid = self.next_tid;
        self.next_tid = self.next_tid.wrapping_add(1).max(1);
        self.cmd.set_read_timeout(Some(timeout))?;

        let mut p = Vec::with_capacity(10 + params.len() * 4);
        let phase: u32 = if matches!(data, DataPhase::Out(_)) {
            2
        } else {
            1
        };
        p.extend_from_slice(&phase.to_le_bytes());
        p.extend_from_slice(&code.to_le_bytes());
        p.extend_from_slice(&tid.to_le_bytes());
        for v in params.iter().take(5) {
            p.extend_from_slice(&v.to_le_bytes());
        }
        write_packet(&mut self.cmd, CMD_REQUEST, &p)?;

        if let DataPhase::Out(bytes) = data {
            let mut s = Vec::with_capacity(12);
            s.extend_from_slice(&tid.to_le_bytes());
            s.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            write_packet(&mut self.cmd, START_DATA, &s)?;
            let mut chunks = bytes.chunks(DATA_BLOCK).peekable();
            if chunks.peek().is_none() {
                write_packet(&mut self.cmd, END_DATA, &tid.to_le_bytes())?;
            }
            while let Some(c) = chunks.next() {
                let mut d = Vec::with_capacity(4 + c.len());
                d.extend_from_slice(&tid.to_le_bytes());
                d.extend_from_slice(c);
                write_packet(
                    &mut self.cmd,
                    if chunks.peek().is_some() {
                        DATA
                    } else {
                        END_DATA
                    },
                    &d,
                )?;
            }
        }

        let mut received = Vec::new();
        loop {
            let (t, d) = read_packet(&mut self.cmd).map_err(|e| match e {
                Error::Io(ref io)
                    if matches!(
                        io.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    Error::Timeout("wi-fi read")
                }
                other => other,
            })?;
            match t {
                START_DATA => {
                    let total = u64_at(&d, 4) as usize;
                    received = Vec::with_capacity(total.min(256 << 20));
                }
                DATA | END_DATA => received.extend_from_slice(d.get(4..).unwrap_or(&[])),
                CMD_RESPONSE => {
                    let rc = u16_at(&d, 0);
                    let params = d
                        .get(6..)
                        .unwrap_or(&[])
                        .chunks_exact(4)
                        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    return Ok(Response {
                        code: rc,
                        params,
                        data: received,
                    });
                }
                PING => write_packet(&mut self.cmd, PONG, &[])?,
                other => log::debug!("ignoring PTP/IP packet type {other}"),
            }
        }
    }

    fn describe(&self) -> String {
        format!("Wi-Fi {} ({})", self.camera_name, self.addr.ip())
    }
    fn kind(&self) -> LinkKind {
        LinkKind::Wifi
    }
    fn reset_transaction_id(&mut self) {
        self.next_tid = 1;
    }
}

fn write_packet(s: &mut TcpStream, kind: u32, payload: &[u8]) -> Result<()> {
    let mut b = Vec::with_capacity(8 + payload.len());
    b.extend_from_slice(&((8 + payload.len()) as u32).to_le_bytes());
    b.extend_from_slice(&kind.to_le_bytes());
    b.extend_from_slice(payload);
    s.write_all(&b)?;
    Ok(())
}

fn read_packet(s: &mut TcpStream) -> Result<(u32, Vec<u8>)> {
    let mut h = [0u8; 8];
    s.read_exact(&mut h)?;
    let len = u32_at(&h, 0) as usize;
    if !(8..=64 << 20).contains(&len) {
        return Err(Error::Protocol(format!("bad PTP/IP packet length {len}")));
    }
    let mut d = vec![0u8; len - 8];
    s.read_exact(&mut d)?;
    Ok((u32_at(&h, 4), d))
}

fn utf16z(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// Make a GUID from a seed string (e.g. the machine name), stable across runs.
pub fn guid_from(seed: &str) -> [u8; 16] {
    // FNV-1a, twice with different offsets: deterministic and dependency-free.
    let mut out = [0u8; 16];
    for (half, offset) in [
        (0usize, 0xcbf2_9ce4_8422_2325u64),
        (8, 0x8422_2325_cbf2_9ce4),
    ] {
        let mut h = offset;
        for b in seed.bytes().chain("obscura".bytes()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        out[half..half + 8].copy_from_slice(&h.to_le_bytes());
    }
    out
}
