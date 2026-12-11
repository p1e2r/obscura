//! PTP over the Windows camera driver's MTP extension commands, with fake drivers: the framing
//! (reads, writes, response codes and parameters), the fast/classic choice, the fallback to
//! 1 MB reads, and a whole camera session (live view, capture) over the simulated camera.

use std::collections::HashMap;
use std::time::Duration;

use obscura::ptp::{op, DeviceInfo, Response};
use obscura::transport::sim::{SimModel, SimTransport};
use obscura::transport::wpd_ptp::{
    choose_mode, Mode, MtpExt, ReadStart, WpdPtpTransport, CLASSIC_BLOCK, FAST_DOWNLOAD_CHUNK,
};
use obscura::transport::{DataPhase, Transport};
use obscura::{Camera, Error, Options};

/// What the fake driver was asked to do.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Opcodes,
    Exec(u16, Vec<u32>),
    ExecRead(u16, Vec<u32>),
    Read(u32),
    ExecWrite(u16, Vec<u32>, u64),
    Write(usize),
    End,
}

struct Pending {
    resp: Response,
    pos: usize,
    write: Option<(u16, Vec<u32>, Vec<u8>)>,
}

/// A WPD driver in front of the simulated camera: the session is the driver's (as on Windows).
struct SimDriver {
    sim: SimTransport,
    report_total: bool,
    ops: Option<Vec<u16>>,
    calls: Vec<Call>,
    open: HashMap<String, Pending>,
    next_ctx: u32,
}

impl SimDriver {
    fn new(report_total: bool) -> SimDriver {
        let mut sim = SimTransport::with_model(SimModel::R100);
        let di = sim
            .transaction(
                op::GET_DEVICE_INFO,
                &[],
                DataPhase::In,
                Duration::from_secs(1),
            )
            .unwrap();
        let ops = DeviceInfo::parse(&di.data)
            .unwrap()
            .operations
            .into_iter()
            .filter(|c| *c >= 0x9000)
            .collect();
        assert!(sim
            .transaction(
                op::OPEN_SESSION,
                &[1],
                DataPhase::None,
                Duration::from_secs(1)
            )
            .unwrap()
            .ok());
        SimDriver {
            sim,
            report_total,
            ops: Some(ops),
            calls: vec![],
            open: HashMap::new(),
            next_ctx: 0,
        }
    }
    fn ctx(&mut self) -> String {
        self.next_ctx += 1;
        format!("{{ctx-{}}}", self.next_ctx)
    }
}

impl MtpExt for SimDriver {
    fn vendor_opcodes(&mut self) -> obscura::Result<Vec<u16>> {
        self.calls.push(Call::Opcodes);
        self.ops
            .clone()
            .ok_or_else(|| Error::Usb("not supported".into()))
    }
    fn execute(&mut self, code: u16, params: &[u32]) -> obscura::Result<(u16, Vec<u32>)> {
        self.calls.push(Call::Exec(code, params.to_vec()));
        let r = self
            .sim
            .transaction(code, params, DataPhase::None, Duration::from_secs(5))?;
        Ok((r.code, r.params))
    }
    fn execute_read(&mut self, code: u16, params: &[u32]) -> obscura::Result<ReadStart> {
        self.calls.push(Call::ExecRead(code, params.to_vec()));
        let resp = self
            .sim
            .transaction(code, params, DataPhase::In, Duration::from_secs(5))?;
        let total = if self.report_total {
            resp.data.len() as u64
        } else {
            0
        };
        let context = self.ctx();
        self.open.insert(
            context.clone(),
            Pending {
                resp,
                pos: 0,
                write: None,
            },
        );
        Ok(ReadStart {
            context,
            total,
            optimal: 256 << 10,
        })
    }
    fn read(&mut self, context: &str, want: u32, out: &mut Vec<u8>) -> obscura::Result<u32> {
        self.calls.push(Call::Read(want));
        let p = self
            .open
            .get_mut(context)
            .expect("read on an unknown context");
        let n = (p.resp.data.len() - p.pos).min(want as usize);
        out.extend_from_slice(&p.resp.data[p.pos..p.pos + n]);
        p.pos += n;
        Ok(n as u32)
    }
    fn execute_write(&mut self, code: u16, params: &[u32], total: u64) -> obscura::Result<String> {
        self.calls
            .push(Call::ExecWrite(code, params.to_vec(), total));
        let context = self.ctx();
        self.open.insert(
            context.clone(),
            Pending {
                resp: Response::default(),
                pos: 0,
                write: Some((code, params.to_vec(), vec![])),
            },
        );
        Ok(context)
    }
    fn write(&mut self, context: &str, data: &[u8]) -> obscura::Result<()> {
        self.calls.push(Call::Write(data.len()));
        let p = self
            .open
            .get_mut(context)
            .expect("write on an unknown context");
        p.write
            .as_mut()
            .expect("write on a read")
            .2
            .extend_from_slice(data);
        Ok(())
    }
    fn end(&mut self, context: &str) -> obscura::Result<(u16, Vec<u32>)> {
        self.calls.push(Call::End);
        let p = self
            .open
            .remove(context)
            .expect("end of an unknown context");
        if let Some((code, params, data)) = p.write {
            let r = self.sim.transaction(
                code,
                &params,
                DataPhase::Out(&data),
                Duration::from_secs(5),
            )?;
            return Ok((r.code, r.params));
        }
        Ok((p.resp.code, p.resp.params))
    }
    fn name(&self) -> String {
        "Canon EOS R100 (fake driver)".into()
    }
}

/// A driver that answers every read with `len` bytes of a pattern, and refuses reads bigger
/// than `max_read` (when set) the way a driver with a transfer limit would.
struct BlobDriver {
    len: usize,
    report_total: bool,
    max_read: Option<u32>,
    calls: Vec<Call>,
    pos: usize,
}

fn blob_byte(i: usize) -> u8 {
    (i * 7 % 251) as u8
}

impl MtpExt for BlobDriver {
    fn vendor_opcodes(&mut self) -> obscura::Result<Vec<u16>> {
        Ok(vec![])
    }
    fn execute(&mut self, code: u16, params: &[u32]) -> obscura::Result<(u16, Vec<u32>)> {
        self.calls.push(Call::Exec(code, params.to_vec()));
        Ok((0x2001, vec![params.len() as u32, 0xABCD]))
    }
    fn execute_read(&mut self, code: u16, params: &[u32]) -> obscura::Result<ReadStart> {
        self.calls.push(Call::ExecRead(code, params.to_vec()));
        self.pos = 0;
        Ok(ReadStart {
            context: "{blob}".into(),
            total: if self.report_total {
                self.len as u64
            } else {
                0
            },
            optimal: 0,
        })
    }
    fn read(&mut self, context: &str, want: u32, out: &mut Vec<u8>) -> obscura::Result<u32> {
        assert_eq!(context, "{blob}");
        self.calls.push(Call::Read(want));
        if self.max_read.is_some_and(|m| want > m) {
            return Err(Error::Usb("buffer too big".into()));
        }
        let n = (self.len - self.pos).min(want as usize);
        out.extend((self.pos..self.pos + n).map(blob_byte));
        self.pos += n;
        Ok(n as u32)
    }
    fn execute_write(&mut self, code: u16, params: &[u32], total: u64) -> obscura::Result<String> {
        self.calls
            .push(Call::ExecWrite(code, params.to_vec(), total));
        Ok("{blob}".into())
    }
    fn write(&mut self, _: &str, data: &[u8]) -> obscura::Result<()> {
        self.calls.push(Call::Write(data.len()));
        Ok(())
    }
    fn end(&mut self, context: &str) -> obscura::Result<(u16, Vec<u32>)> {
        assert_eq!(context, "{blob}");
        self.calls.push(Call::End);
        Ok((0x2001, vec![7]))
    }
    fn name(&self) -> String {
        "blob".into()
    }
}

fn blob(len: usize, report_total: bool, mode: Mode) -> WpdPtpTransport<BlobDriver> {
    WpdPtpTransport::new(
        BlobDriver {
            len,
            report_total,
            max_read: None,
            calls: vec![],
            pos: 0,
        },
        mode,
    )
}

fn reads(calls: &[Call]) -> Vec<u32> {
    calls
        .iter()
        .filter_map(|c| match c {
            Call::Read(n) => Some(*n),
            _ => None,
        })
        .collect()
}

const T: Duration = Duration::from_secs(5);

#[test]
fn operation_without_data() {
    let mut t = blob(0, true, Mode::Fast);
    let r = t
        .transaction(0x9114, &[1, 2, 3], DataPhase::None, T)
        .unwrap();
    assert_eq!(r.code, 0x2001);
    assert_eq!(r.params, vec![3, 0xABCD]);
    assert!(r.data.is_empty());
    assert_eq!(t.device().calls, vec![Call::Exec(0x9114, vec![1, 2, 3])]);
    assert!(t.owns_session());
}

#[test]
fn read_with_known_size() {
    for (mode, len) in [
        (Mode::Fast, 150_000),
        (Mode::Fast, 9_500_000),
        (Mode::Classic, 150_000),
        (Mode::Classic, 3_000_000),
    ] {
        let mut t = blob(len, true, mode);
        let r = t
            .transaction(op::GET_OBJECT, &[0x42], DataPhase::In, T)
            .unwrap();
        assert_eq!(r.code, 0x2001);
        assert_eq!(r.params, vec![7]);
        assert_eq!(r.data.len(), len);
        assert!(r.data.iter().enumerate().all(|(i, b)| *b == blob_byte(i)));
        let calls = &t.device().calls;
        assert_eq!(calls[0], Call::ExecRead(op::GET_OBJECT, vec![0x42]));
        assert_eq!(*calls.last().unwrap(), Call::End);
        let rd = reads(calls);
        let block = if mode == Mode::Fast { 4 << 20 } else { 1 << 20 };
        assert_eq!(rd.len(), len.div_ceil(block), "{mode:?} {len}: {rd:?}");
        // never more asked than is coming
        assert_eq!(rd.iter().map(|n| *n as usize).sum::<usize>(), len);
    }
}

#[test]
fn read_with_unknown_size() {
    // classic: 1 MB reads, a megabyte of empty buffer even for a live view frame
    let mut t = blob(150_000, false, Mode::Classic);
    let r = t
        .transaction(
            op::EOS_GET_VIEWFINDER_DATA,
            &[0x0020_0000, 0, 0],
            DataPhase::In,
            T,
        )
        .unwrap();
    assert_eq!(r.data.len(), 150_000);
    assert_eq!(reads(&t.device().calls), vec![CLASSIC_BLOCK]);

    // fast: a small first guess, then bigger blocks; the next frame is read in one go sized
    // to the last one
    let mut t = blob(150_000, false, Mode::Fast);
    let r = t
        .transaction(
            op::EOS_GET_VIEWFINDER_DATA,
            &[0x0020_0000, 0, 0],
            DataPhase::In,
            T,
        )
        .unwrap();
    assert_eq!(r.data.len(), 150_000);
    assert!(r.data.iter().enumerate().all(|(i, b)| *b == blob_byte(i)));
    assert_eq!(reads(&t.device().calls), vec![64 << 10, 4 << 20]);
    t.device_mut().calls.clear();
    let r = t
        .transaction(
            op::EOS_GET_VIEWFINDER_DATA,
            &[0x0020_0000, 0, 0],
            DataPhase::In,
            T,
        )
        .unwrap();
    assert_eq!(r.data.len(), 150_000);
    let rd = reads(&t.device().calls);
    assert_eq!(rd.len(), 1, "{rd:?}");
    assert!(rd[0] >= 150_000 && rd[0] <= 256 << 10, "{rd:?}");
}

#[test]
fn write_in_pieces() {
    let mut t = blob(0, true, Mode::Fast);
    let data = vec![9u8; 2_500_000];
    let r = t
        .transaction(0x9110, &[], DataPhase::Out(&data), T)
        .unwrap();
    assert_eq!(r.code, 0x2001);
    assert_eq!(
        t.device().calls,
        vec![
            Call::ExecWrite(0x9110, vec![], 2_500_000),
            Call::Write(1 << 20),
            Call::Write(1 << 20),
            Call::Write(2_500_000 - (2 << 20)),
            Call::End
        ]
    );
}

#[test]
fn big_reads_refused_fall_back_to_1mb() {
    let mut t = WpdPtpTransport::new(
        BlobDriver {
            len: 3_000_000,
            report_total: true,
            max_read: Some(1 << 20),
            calls: vec![],
            pos: 0,
        },
        Mode::Fast,
    );
    let r = t
        .transaction(op::GET_PARTIAL_OBJECT, &[1, 0, 3_000_000], DataPhase::In, T)
        .unwrap();
    assert_eq!(r.data.len(), 3_000_000);
    assert!(r.data.iter().enumerate().all(|(i, b)| *b == blob_byte(i)));
    // the refused read, the transfer ended, the operation run again in 1 MB reads
    let ends = t.device().calls.iter().filter(|c| **c == Call::End).count();
    assert_eq!(ends, 2);
    assert_eq!(
        reads(&t.device().calls),
        vec![3_000_000, 1 << 20, 1 << 20, 3_000_000 - (2 << 20)]
    );
    // and it stays at 1 MB
    t.device_mut().calls.clear();
    t.transaction(op::GET_PARTIAL_OBJECT, &[1, 0, 3_000_000], DataPhase::In, T)
        .unwrap();
    assert_eq!(reads(&t.device().calls).len(), 3);
}

#[test]
fn mode_choice() {
    let mut d = SimDriver::new(true);
    assert_eq!(choose_mode(&mut d, None).0, Mode::Fast);
    assert_eq!(choose_mode(&mut d, Some("1")).0, Mode::Fast);
    let (m, why) = choose_mode(&mut d, Some("0"));
    assert_eq!(m, Mode::Classic);
    assert!(why.contains("OBSCURA_WPD_PTP"));
    // a driver that does not pass live view through
    d.ops
        .as_mut()
        .unwrap()
        .retain(|c| *c != op::EOS_GET_VIEWFINDER_DATA);
    let (m, why) = choose_mode(&mut d, None);
    assert_eq!(m, Mode::Classic);
    assert!(why.contains("0x9153"), "{why}");
    // no list at all
    d.ops = None;
    assert_eq!(choose_mode(&mut d, None).0, Mode::Classic);
    assert_eq!(Mode::Fast.label(), "wpd-ptp fast");
    assert_eq!(Mode::Classic.label(), "wpd classic");
}

/// Settings, live view and two captures over the fake driver.
fn session(mode: Mode, report_total: bool) {
    let t = WpdPtpTransport::new(SimDriver::new(report_total), mode);
    assert_eq!(
        t.download_chunk(),
        if mode == Mode::Fast {
            FAST_DOWNLOAD_CHUNK
        } else {
            CLASSIC_BLOCK
        }
    );
    let mut cam = Camera::open(Box::new(t), Options::default()).unwrap();
    assert!(cam.model().contains("R100"));
    assert!(cam.link_description().contains("fake driver"));

    // settings go out through a data phase to write
    assert_eq!(cam.set("iso", "800").unwrap().value, "800");

    let mut frames = 0;
    for _ in 0..200 {
        if let Some(j) = cam.live_view_frame().unwrap() {
            assert!(
                j.starts_with(&[0xFF, 0xD8]),
                "live view frame is not a JPEG"
            );
            frames += 1;
            if frames == 5 {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(frames, 5);
    cam.stop_live_view().unwrap();

    let photo = cam.capture().unwrap();
    assert!(photo.is_jpeg());
    assert!(photo.width > 0);
    let photo2 = cam.capture().unwrap();
    assert!(photo2.is_jpeg());
    cam.close().unwrap();
}

#[test]
fn camera_session_fast() {
    session(Mode::Fast, true);
    session(Mode::Fast, false);
}

#[test]
fn camera_session_classic() {
    session(Mode::Classic, true);
    session(Mode::Classic, false);
}
