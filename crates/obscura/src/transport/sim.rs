//! A simulated Canon EOS body (R100 by default, or R50) that speaks the same Canon PTP dialect as
//! the real camera, so the whole stack (library, daemon, booth) can be tested without hardware.
//! Live view is an animated test scene; captures are real JPEGs.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::{DataPhase, LinkKind, Transport};
use crate::canon::events::build;
use crate::canon::props::{self, code, QualityPart};
use crate::error::Result;
use crate::ptp::{op, rc, u32_at, DeviceInfo, Response, VENDOR_CANON};

/// Trouble the simulated camera can be told to have, for testing what happens when a real
/// camera is unplugged, hangs, is busy or refuses live view. Global: one simulated camera at a time.
pub mod fault {
    use std::sync::Mutex;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Fault {
        None,
        /// Cable pulled / battery died / camera asleep: every call fails, and it can't be opened.
        Unplugged,
        /// The driver stops answering (seen with Windows' camera driver): calls block until the
        /// fault is cleared, then fail as disconnected.
        Hang,
        /// The shutter release answers "busy".
        Busy,
        /// Live view refused (camera in a menu or playback).
        LiveViewRefused,
    }

    static FAULT: Mutex<Fault> = Mutex::new(Fault::None);
    static LV_DELAY_MS: Mutex<u64> = Mutex::new(25);
    static PRESSES: Mutex<u32> = Mutex::new(0);

    /// Someone presses the shutter button on the camera itself.
    pub fn press_shutter_button() {
        *PRESSES.lock().unwrap() += 1;
    }
    pub(super) fn take_presses() -> u32 {
        std::mem::take(&mut *PRESSES.lock().unwrap())
    }

    pub fn set(f: Fault) {
        *FAULT.lock().unwrap() = f;
    }
    pub fn get() -> Fault {
        *FAULT.lock().unwrap()
    }
    /// How long one live view frame takes to arrive (Windows' camera driver is slow).
    pub fn set_live_view_delay_ms(ms: u64) {
        *LV_DELAY_MS.lock().unwrap() = ms;
    }
    pub fn live_view_delay_ms() -> u64 {
        *LV_DELAY_MS.lock().unwrap()
    }
}

/// Which body the simulator pretends to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimModel {
    /// EOS R100 (USB 04A9:3312): one batch of properties, JPEG/RAW/C-RAW.
    R100,
    /// EOS R50 (USB 04A9:330D): DeviceInfo as the R50 reports it ("Canon.Inc", firmware 3-1.2.0,
    /// CR3/HEIF/MP4 capture formats), properties in two batches.
    R50,
    /// EOS R50 with HDR PQ shooting on: HEIF instead of JPEG.
    R50HdrPq,
}

impl SimModel {
    pub fn parse(s: &str) -> Option<SimModel> {
        let s = s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
        Some(
            match s.trim_start_matches("canon").trim_start_matches("eos") {
                "" | "r100" => SimModel::R100,
                "r50" => SimModel::R50,
                "r50hdr" | "r50hdrpq" => SimModel::R50HdrPq,
                _ => return None,
            },
        )
    }
    pub fn usb_pid(self) -> u16 {
        match self {
            SimModel::R100 => 0x3312,
            SimModel::R50 | SimModel::R50HdrPq => 0x330D,
        }
    }
    fn is_r50(self) -> bool {
        self != SimModel::R100
    }
}

static DEFAULT_MODEL: std::sync::Mutex<SimModel> = std::sync::Mutex::new(SimModel::R100);

/// The body [`crate::Camera::open_sim`] simulates (R100 unless set).
pub fn set_default_model(m: SimModel) {
    *DEFAULT_MODEL.lock().unwrap() = m;
}
pub fn default_model() -> SimModel {
    *DEFAULT_MODEL.lock().unwrap()
}

/// HEIF image type in the image-format property. Not confirmed on a real body: Canon's PTP
/// encoding of HEIF is not public; only "not JPEG" matters to Obscura.
const KIND_HEIF: u32 = 8;
const FORMAT_HEIF: u16 = 0xB10B;

/// Photo size for the image quality set, like the R100 and R50 (JPEG part of a RAW+JPEG).
fn capture_size(quality: &[u8]) -> (u16, u16) {
    let size = props::parse_quality(quality)
        .and_then(|(q, _)| q.into_iter().find(|p| p.kind == 1 || p.kind == KIND_HEIF))
        .map_or(0, |p| p.size);
    match size {
        1 => (3984, 2656),
        0xe => (2976, 1984),
        0xf => (2400, 1600),
        _ => (6000, 4000),
    }
}
const LV_W: u16 = 960;
const LV_H: u16 = 640;

pub struct SimTransport {
    model: SimModel,
    /// properties the camera sends with its second batch of events (R50)
    later: Vec<u8>,
    props: HashMap<u16, Vec<u8>>,
    allowed: Vec<(u16, Vec<u32>)>,
    queue: Vec<u8>,
    initial_sent: bool,
    objects: HashMap<u32, Vec<u8>>,
    /// photos for the computer still in the camera's memory (it holds only a few)
    in_ram: std::collections::HashSet<u32>,
    next_handle: u32,
    shots: u32,
    start: Instant,
}

impl Default for SimTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl SimTransport {
    /// A simulated R100.
    pub fn new() -> Self {
        Self::with_model(SimModel::R100)
    }

    pub fn with_model(model: SimModel) -> Self {
        let mut p: HashMap<u16, Vec<u8>> = HashMap::new();
        let u = |v: u32| v.to_le_bytes().to_vec();
        p.insert(code::AE_MODE, u(3)[..2].to_vec());
        p.insert(code::ISO, u(0x58)[..2].to_vec());
        p.insert(code::SHUTTER_SPEED, u(0x70)[..2].to_vec());
        p.insert(code::APERTURE, u(0x30)[..2].to_vec());
        p.insert(code::EXP_COMPENSATION, vec![0]);
        p.insert(code::WHITE_BALANCE, vec![0]);
        p.insert(code::PICTURE_STYLE, vec![0x87]);
        p.insert(code::METERING, vec![3]);
        p.insert(code::FOCUS_MODE, u(0));
        p.insert(code::LV_AF_SYSTEM, u(2));
        p.insert(code::DRIVE_MODE, u(0)[..2].to_vec());
        p.insert(code::COLOR_TEMPERATURE, u(5200));
        p.insert(code::COLOR_SPACE, u(1)[..2].to_vec());
        p.insert(code::BATTERY, u(2)[..2].to_vec());
        p.insert(code::AVAILABLE_SHOTS, u(1240));
        p.insert(code::CAPTURE_DESTINATION, u(props::DEST_CARD));
        p.insert(code::EVF_OUTPUT_DEVICE, u(1));
        p.insert(code::EVF_MODE, u(0)[..2].to_vec());
        p.insert(code::ALO, u(0x10000));
        p.insert(code::AUTO_POWER_OFF, u(60));
        p.insert(
            code::IMAGE_FORMAT,
            props::encode_quality(&[QualityPart {
                kind: 1,
                size: 1,
                compression: 2,
            }]),
        );
        if model == SimModel::R50HdrPq {
            p.insert(
                code::IMAGE_FORMAT,
                props::encode_quality(&[QualityPart {
                    kind: KIND_HEIF,
                    size: 0,
                    compression: 3,
                }]),
            );
        }
        p.insert(code::LENS_NAME, b"RF-S18-45mm F4.5-6.3 IS STM\0".to_vec());
        let serial = match model {
            SimModel::R100 => "SIM000R100\0",
            _ => "SIM0000R50\0",
        };
        p.insert(code::SERIAL_NUMBER, serial.as_bytes().to_vec());
        p.insert(code::OWNER, b"\0".to_vec());
        p.insert(code::ARTIST, b"\0".to_vec());
        p.insert(code::COPYRIGHT, b"\0".to_vec());
        let allowed = vec![
            (
                code::ISO,
                vec![
                    0, 0x48, 0x4b, 0x4d, 0x50, 0x53, 0x55, 0x58, 0x5b, 0x5d, 0x60, 0x63, 0x65,
                    0x68, 0x70, 0x78, 0x80,
                ],
            ),
            (
                code::SHUTTER_SPEED,
                vec![
                    0x38, 0x48, 0x50, 0x58, 0x60, 0x63, 0x65, 0x68, 0x6b, 0x6d, 0x70, 0x73, 0x75,
                    0x78, 0x80, 0x88, 0x90, 0x98,
                ],
            ),
            (
                code::APERTURE,
                vec![
                    0x28, 0x2b, 0x2d, 0x30, 0x33, 0x35, 0x38, 0x3b, 0x3d, 0x40, 0x43, 0x45, 0x48,
                    0x4b, 0x4d, 0x50,
                ],
            ),
            (
                code::EXP_COMPENSATION,
                vec![
                    0xe8, 0xeb, 0xed, 0xf0, 0xf3, 0xf5, 0xf8, 0xfb, 0xfd, 0, 3, 5, 8, 0x0b, 0x0d,
                    0x10, 0x13, 0x15, 0x18,
                ],
            ),
            (code::WHITE_BALANCE, vec![0, 23, 1, 8, 2, 3, 4, 5, 6, 9]),
            (
                code::PICTURE_STYLE,
                vec![
                    0x87, 0x81, 0x82, 0x83, 0x88, 0x84, 0x85, 0x86, 0x21, 0x22, 0x23,
                ],
            ),
            (code::METERING, vec![3, 4, 1, 5]),
            (code::FOCUS_MODE, vec![0, 1, 2, 3]),
            (code::LV_AF_SYSTEM, vec![2, 1, 4, 14]),
            (code::DRIVE_MODE, vec![0, 1, 0x10, 0x11]),
            (
                code::COLOR_TEMPERATURE,
                (25..=100).map(|k| k * 100).collect(),
            ),
            (code::COLOR_SPACE, vec![1, 2]),
            (
                code::CAPTURE_DESTINATION,
                vec![props::DEST_CARD, props::DEST_PC],
            ),
            (code::ALO, vec![0x10000, 0x10101, 0x10202, 0x10303]),
        ];
        SimTransport {
            model,
            later: Vec::new(),
            props: p,
            allowed,
            queue: Vec::new(),
            initial_sent: false,
            objects: HashMap::new(),
            in_ram: Default::default(),
            next_handle: 0x9000_0001,
            shots: 0,
            start: Instant::now(),
        }
    }

    fn device_info(&self) -> DeviceInfo {
        let mut d = Self::r100_device_info();
        if self.model.is_r50() {
            // as libgphoto2 issue #1019 shows the R50's summary
            d.manufacturer = "Canon.Inc".into();
            d.model = "Canon EOS R50 (simulated)".into();
            d.device_version = "3-1.2.0".into();
            d.serial_number = "SIM0000R50".into();
            d.capture_formats = vec![0x3801, 0xB108, FORMAT_HEIF, 0xB982];
            d.image_formats = d.capture_formats.clone();
        }
        d
    }

    fn r100_device_info() -> DeviceInfo {
        DeviceInfo {
            standard_version: 100,
            vendor_extension_id: VENDOR_CANON,
            vendor_extension_version: 100,
            vendor_extension_desc: String::new(),
            functional_mode: 0,
            operations: vec![
                op::GET_DEVICE_INFO,
                op::OPEN_SESSION,
                op::CLOSE_SESSION,
                op::GET_OBJECT_INFO,
                op::GET_OBJECT,
                op::GET_PARTIAL_OBJECT,
                op::EOS_SET_DEVICE_PROP_VALUE_EX,
                op::EOS_SET_REMOTE_MODE,
                op::EOS_SET_EVENT_MODE,
                op::EOS_GET_EVENT,
                op::EOS_TRANSFER_COMPLETE,
                op::EOS_PC_HDD_CAPACITY,
                op::EOS_KEEP_DEVICE_ON,
                op::EOS_REQUEST_DEVICE_PROP_VALUE,
                op::EOS_REMOTE_RELEASE_ON,
                op::EOS_REMOTE_RELEASE_OFF,
                op::EOS_GET_VIEWFINDER_DATA,
                op::EOS_DO_AF,
                op::EOS_ZOOM,
                op::EOS_AF_CANCEL,
            ],
            events: vec![],
            properties: vec![],
            capture_formats: vec![0x3801],
            image_formats: vec![0x3801],
            manufacturer: "Canon Inc.".into(),
            model: "Canon EOS R100 (simulated)".into(),
            device_version: "1-1.2.0".into(),
            serial_number: "SIM000R100".into(),
        }
    }

    fn queue_all(&mut self) {
        let mut codes: Vec<u16> = self.props.keys().copied().collect();
        codes.sort();
        for c in codes {
            let v = self.props[&c].clone();
            let ev = build::prop_value(c, &v);
            // the R50 sends the live view / destination part of its list a poll later
            if self.model.is_r50() && c >= code::CAPTURE_DESTINATION {
                self.later.extend(ev);
            } else {
                self.queue.extend(ev);
            }
        }
        for (c, vals) in self.allowed.clone() {
            self.queue.extend(build::allowed(c, &vals));
        }
        let opts = self.quality_options();
        let mut items = Vec::new();
        for q in &opts {
            items.extend(props::encode_quality(q));
        }
        self.queue.extend(build::allowed_raw(
            code::IMAGE_FORMAT,
            opts.len() as u32,
            &items,
        ));
    }

    fn quality_options(&self) -> Vec<Vec<QualityPart>> {
        let q = |kind, size, compression| QualityPart {
            kind,
            size,
            compression,
        };
        match self.model {
            SimModel::R100 => self.r100_quality_options(),
            // R50: L/M/S1/S2 fine+normal, RAW, C-RAW, and both RAWs with L Fine
            SimModel::R50 => {
                let mut v = Vec::new();
                for size in [0, 1, 0xe, 0xf] {
                    for comp in [3, 2] {
                        v.push(vec![q(1, size, comp)]);
                    }
                }
                v.push(vec![q(6, 0, 4)]);
                v.push(vec![q(6, 0, 3)]);
                v.push(vec![q(6, 0, 4), q(1, 0, 3)]);
                v.push(vec![q(6, 0, 3), q(1, 0, 3)]);
                v
            }
            // HDR PQ on: HEIF in place of every JPEG
            SimModel::R50HdrPq => {
                let mut v = Vec::new();
                for size in [0, 1, 0xe, 0xf] {
                    for comp in [3, 2] {
                        v.push(vec![q(KIND_HEIF, size, comp)]);
                    }
                }
                v.push(vec![q(6, 0, 4)]);
                v.push(vec![q(6, 0, 4), q(KIND_HEIF, 0, 3)]);
                v
            }
        }
    }

    fn r100_quality_options(&self) -> Vec<Vec<QualityPart>> {
        // image quality options: L/M/S1/S2 fine+normal, RAW, RAW+L
        vec![
            vec![QualityPart {
                kind: 1,
                size: 0,
                compression: 3,
            }],
            vec![QualityPart {
                kind: 1,
                size: 0,
                compression: 2,
            }],
            vec![QualityPart {
                kind: 1,
                size: 1,
                compression: 3,
            }],
            vec![QualityPart {
                kind: 1,
                size: 1,
                compression: 2,
            }],
            vec![QualityPart {
                kind: 1,
                size: 0xe,
                compression: 3,
            }],
            vec![QualityPart {
                kind: 1,
                size: 0xf,
                compression: 3,
            }],
            vec![QualityPart {
                kind: 6,
                size: 0,
                compression: 4,
            }],
            vec![
                QualityPart {
                    kind: 6,
                    size: 0,
                    compression: 4,
                },
                QualityPart {
                    kind: 1,
                    size: 0,
                    compression: 3,
                },
            ],
        ]
    }

    fn get_u32(&self, c: u16) -> u32 {
        let v = self.props.get(&c).cloned().unwrap_or_default();
        let mut b = [0u8; 4];
        for (i, x) in v.iter().take(4).enumerate() {
            b[i] = *x;
        }
        u32::from_le_bytes(b)
    }

    fn shoot(&mut self) {
        self.shots += 1;
        let t = self.start.elapsed().as_secs_f32();
        let (w, h) = capture_size(
            &self
                .props
                .get(&code::IMAGE_FORMAT)
                .cloned()
                .unwrap_or_default(),
        );
        let heif = props::parse_quality(
            &self
                .props
                .get(&code::IMAGE_FORMAT)
                .cloned()
                .unwrap_or_default(),
        )
        .is_some_and(|(q, _)| q.iter().any(|p| p.kind == KIND_HEIF));
        let (jpeg, format, name) = if heif {
            // not a real HEIF; only "not a JPEG" matters here
            let mut d = b"\0\0\0\x18ftypheix".to_vec();
            d.resize(200_000, 0x55);
            (d, FORMAT_HEIF, format!("IMG_{:04}.HIF", self.shots))
        } else {
            (
                scene(w, h, t, 92, self.shots),
                0x3801,
                format!("IMG_{:04}.JPG", self.shots),
            )
        };
        let h = self.next_handle;
        self.next_handle += 1;
        if self.get_u32(code::CAPTURE_DESTINATION) == props::DEST_PC {
            self.in_ram.insert(h);
            self.queue
                .extend(build::object_transfer(h, format, jpeg.len() as u32, &name));
        } else {
            // ObjectAddedEx: handle, storage, ofc, ..., size at 0x1c, parent 0x20, name 0x28
            let mut b = vec![0u8; 0x20];
            b[0..4].copy_from_slice(&h.to_le_bytes());
            b[4..8].copy_from_slice(&0x0002_0001u32.to_le_bytes());
            b[8..10].copy_from_slice(&format.to_le_bytes());
            b[0x14..0x18].copy_from_slice(&(jpeg.len() as u32).to_le_bytes());
            b.extend_from_slice(name.as_bytes());
            b.push(0);
            let mut rec = ((8 + b.len()) as u32).to_le_bytes().to_vec();
            rec.extend_from_slice(&0xC181u32.to_le_bytes());
            rec.extend_from_slice(&b);
            self.queue.extend(rec);
            let left = self.get_u32(code::AVAILABLE_SHOTS).saturating_sub(1);
            self.props
                .insert(code::AVAILABLE_SHOTS, left.to_le_bytes().to_vec());
            self.queue.extend(build::prop_value(
                code::AVAILABLE_SHOTS,
                &left.to_le_bytes(),
            ));
        }
        self.objects.insert(h, jpeg);
    }
}

impl Transport for SimTransport {
    fn transaction(
        &mut self,
        opcode: u16,
        params: &[u32],
        data: DataPhase<'_>,
        _timeout: Duration,
    ) -> Result<Response> {
        let ok = |data: Vec<u8>| {
            Ok(Response {
                code: rc::OK,
                params: vec![],
                data,
            })
        };
        let p = |i: usize| params.get(i).copied().unwrap_or(0);
        match fault::get() {
            fault::Fault::Unplugged => return Err(crate::error::Error::Disconnected),
            fault::Fault::Hang => {
                while fault::get() == fault::Fault::Hang {
                    std::thread::sleep(Duration::from_millis(10));
                }
                return Err(crate::error::Error::Disconnected);
            }
            fault::Fault::Busy if opcode == op::EOS_REMOTE_RELEASE_ON => {
                return Ok(Response {
                    code: rc::DEVICE_BUSY,
                    ..Default::default()
                })
            }
            fault::Fault::LiveViewRefused if opcode == op::EOS_GET_VIEWFINDER_DATA => {
                return Ok(Response {
                    code: rc::CANON_OPERATION_REFUSED,
                    ..Default::default()
                })
            }
            _ => {}
        }
        for _ in 0..fault::take_presses() {
            self.shoot();
        }
        match opcode {
            op::GET_DEVICE_INFO => ok(self.device_info().encode()),
            op::OPEN_SESSION
            | op::CLOSE_SESSION
            | op::EOS_SET_REMOTE_MODE
            | op::EOS_KEEP_DEVICE_ON
            | op::EOS_PC_HDD_CAPACITY
            | op::EOS_REQUEST_DEVICE_PROP_VALUE
            | op::EOS_DO_AF
            | op::EOS_ZOOM
            | op::EOS_AF_CANCEL
            | op::EOS_REMOTE_RELEASE_OFF => ok(vec![]),
            op::EOS_SET_EVENT_MODE => {
                if !self.initial_sent {
                    self.initial_sent = true;
                    self.queue_all();
                }
                ok(vec![])
            }
            op::EOS_GET_EVENT => {
                let mut d = std::mem::take(&mut self.queue);
                // a batch held back comes with the next poll
                self.queue = std::mem::take(&mut self.later);
                d.extend(build::end());
                ok(d)
            }
            op::EOS_SET_DEVICE_PROP_VALUE_EX => {
                if let DataPhase::Out(d) = data {
                    let c = u32_at(d, 4) as u16;
                    let width = self.props.get(&c).map(|v| v.len()).unwrap_or(4);
                    let value =
                        if c == code::IMAGE_FORMAT || props::wire_for(c) == props::WireType::Str {
                            d[8..].to_vec()
                        } else {
                            d[8..8 + width.min(4).min(d.len() - 8)].to_vec()
                        };
                    self.props.insert(c, value.clone());
                    self.queue.extend(build::prop_value(c, &value));
                }
                ok(vec![])
            }
            op::EOS_REMOTE_RELEASE_ON => {
                std::thread::sleep(Duration::from_millis(if p(0) == 1 { 120 } else { 30 }));
                if p(0) & 2 != 0 {
                    // like the real camera: its memory for photos to the computer is full
                    if self.in_ram.len() >= 4 {
                        return Ok(Response {
                            code: rc::CANON_CANNOT_MAKE_OBJECT,
                            ..Default::default()
                        });
                    }
                    self.queue.extend(build::status(1));
                    self.shoot();
                    self.queue.extend(build::status(0));
                }
                ok(vec![])
            }
            op::GET_PARTIAL_OBJECT | op::EOS_GET_PARTIAL_OBJECT => match self.objects.get(&p(0)) {
                Some(o) => {
                    let start = (p(1) as usize).min(o.len());
                    let end = (start + p(2) as usize).min(o.len());
                    ok(o[start..end].to_vec())
                }
                None => Ok(Response {
                    code: 0x2009,
                    ..Default::default()
                }),
            },
            op::GET_OBJECT => match self.objects.get(&p(0)) {
                Some(o) => ok(o.clone()),
                None => Ok(Response {
                    code: 0x2009,
                    ..Default::default()
                }),
            },
            op::GET_OBJECT_INFO => match self.objects.get(&p(0)) {
                Some(o) => {
                    let mut d = vec![0u8; 52];
                    d[4..6].copy_from_slice(&0x3801u16.to_le_bytes());
                    d[8..12].copy_from_slice(&(o.len() as u32).to_le_bytes());
                    ok(d)
                }
                None => Ok(Response {
                    code: 0x2009,
                    ..Default::default()
                }),
            },
            op::EOS_TRANSFER_COMPLETE => {
                self.objects.remove(&p(0));
                self.in_ram.remove(&p(0));
                ok(vec![])
            }
            op::EOS_GET_VIEWFINDER_DATA => {
                let on = self.get_u32(code::EVF_MODE) & 0xffff == 1
                    && self.get_u32(code::EVF_OUTPUT_DEVICE) & 2 != 0;
                if !on {
                    return Ok(Response {
                        code: rc::CANON_NOT_READY,
                        ..Default::default()
                    });
                }
                std::thread::sleep(Duration::from_millis(fault::live_view_delay_ms()));
                let jpeg = scene(
                    LV_W,
                    LV_H,
                    self.start.elapsed().as_secs_f32(),
                    70,
                    self.shots,
                );
                let mut d = ((jpeg.len() + 8) as u32).to_le_bytes().to_vec();
                d.extend_from_slice(&1u32.to_le_bytes());
                d.extend_from_slice(&jpeg);
                ok(d)
            }
            _ => Ok(Response {
                code: rc::OPERATION_NOT_SUPPORTED,
                ..Default::default()
            }),
        }
    }

    fn describe(&self) -> String {
        "Simulator".into()
    }
    fn kind(&self) -> LinkKind {
        LinkKind::Simulator
    }
}

/// Render a moving test scene and encode it as JPEG.
fn scene(w: u16, h: u16, t: f32, quality: u8, shots: u32) -> Vec<u8> {
    let (wf, hf) = (w as f32, h as f32);
    let mut px = vec![0u8; w as usize * h as usize * 3];
    let cx = wf * (0.5 + 0.25 * (t * 0.7).sin());
    let cy = hf * (0.55 + 0.12 * (t * 1.3).cos());
    let r = hf * 0.22;
    let hue = (shots as f32 * 0.17) % 1.0;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (xf, yf) = (x as f32, y as f32);
            let i = (y * w as usize + x) * 3;
            // backdrop gradient
            let mut c = [
                (30.0 + 60.0 * yf / hf) as u8,
                (24.0 + 40.0 * xf / wf) as u8,
                (60.0 + 80.0 * (1.0 - yf / hf)) as u8,
            ];
            // floor stripes
            if yf > hf * 0.78 && ((xf / wf * 12.0 + t) as i32) % 2 == 0 {
                c = [c[0] / 2 + 40, c[1] / 2 + 40, c[2] / 2 + 40];
            }
            // "guest"
            let d = ((xf - cx).powi(2) + (yf - cy).powi(2)).sqrt();
            if d < r {
                let s = 1.0 - d / r * 0.4;
                c = [
                    (255.0 * s) as u8,
                    ((90.0 + 120.0 * hue) * s) as u8,
                    (31.0 * s) as u8,
                ];
            }
            // corner marks, so cropping/rotation is visible in the booth
            if (x < 40 || x + 40 > w as usize) && (y < 6 || y + 6 > h as usize)
                || (y < 40 || y + 40 > h as usize) && (x < 6 || x + 6 > w as usize)
            {
                c = [255, 255, 255];
            }
            px[i..i + 3].copy_from_slice(&c);
        }
    }
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, quality);
    let _ = enc.encode(&px, w, h, jpeg_encoder::ColorType::Rgb);
    out
}
