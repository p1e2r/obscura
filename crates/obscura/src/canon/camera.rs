//! High-level Canon EOS camera control: session setup, settings, shutter
//! release, full-resolution download and live view.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::canon::events::{self, Event};
use crate::canon::models::{self, Model};
use crate::canon::props::{self, code, PropDef, Quality, WireType};
use crate::error::{Error, Result};
use crate::ptp::{self, op, rc, DeviceInfo, Response};
use crate::transport::{DataPhase, LinkKind, Transport};

const T_SHORT: Duration = Duration::from_secs(5);
const T_LONG: Duration = Duration::from_secs(20);
/// The first question after opening the link.
const T_FIRST: Duration = Duration::from_secs(10);
const DOWNLOAD_CHUNK: u32 = 1 << 20;
const FORMAT_JPEG: u16 = 0x3801;
/// How long a camera that says "busy" is asked again: the shutter press (still writing the photo
/// before), and one piece of a photo that is being fetched.
const BUSY_RELEASE: Duration = Duration::from_millis(2500);
const BUSY_DOWNLOAD: Duration = Duration::from_secs(5);
/// Pieces in a row that bring nothing before a photo counts as cut off.
const EMPTY_PIECES: u32 = 5;

/// Where photos go when the shutter is released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SaveTo {
    /// Straight to this computer (fastest; nothing is written to the card).
    #[default]
    Computer,
    /// To the memory card; the library downloads a copy from the card.
    Card,
}

pub use crate::canon::props::PhotoSize;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Options {
    pub save_to: SaveTo,
    /// If autofocus fails, still take the picture (good for unattended use).
    pub shoot_on_af_fail: bool,
    /// On connect, set the image quality to the JPEG size in `photo_size`. Off: the camera's own
    /// setting is never changed (same as `photo_size: camera`).
    pub best_quality: bool,
    /// Which JPEG the camera makes (see [`PhotoSize`]). Default `small`: S1 (about 3000 px), plenty
    /// for prints and much faster to transfer and decode than L.
    pub photo_size: PhotoSize,
    /// Keep the camera's own screen on while live view streams to the computer.
    pub keep_camera_screen: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            save_to: SaveTo::Computer,
            shoot_on_af_fail: true,
            best_quality: true,
            photo_size: PhotoSize::Small,
            keep_camera_screen: false,
        }
    }
}

/// A downloaded photo.
#[derive(Debug, Clone)]
pub struct Photo {
    pub data: Vec<u8>,
    pub name: String,
    /// PTP object format (0x3801 JPEG, 0xB108 CR3 ...).
    pub format: u16,
    pub width: u32,
    pub height: u32,
    /// The RAW file of a RAW+JPEG shot, if any.
    pub raw: Option<Vec<u8>>,
    pub took: Duration,
}

impl Photo {
    pub fn is_jpeg(&self) -> bool {
        self.format == FORMAT_JPEG || self.data.starts_with(&[0xFF, 0xD8])
    }
}

/// One camera setting as shown to users and APIs.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Setting {
    pub key: String,
    pub name: String,
    pub code: u16,
    pub group: props::Group,
    /// Current value as text ("1/125", "5.6", "L Fine JPEG" ...).
    pub value: String,
    /// Current raw numeric value, when the property is numeric.
    pub raw: Option<u32>,
    /// Values the camera accepts right now (empty = free value or read-only).
    pub options: Vec<String>,
    pub writable: bool,
}

#[derive(Debug, Default, Clone)]
struct PropState {
    raw: Vec<u8>,
    allowed: Vec<u32>,
    qualities: Vec<Quality>,
}

#[derive(Debug, Clone)]
struct PendingObject {
    handle: u32,
    format: u16,
    size: u64,
    name: String,
    in_ram: bool,
}

pub struct Camera {
    t: Box<dyn Transport>,
    info: DeviceInfo,
    /// What is known about this body (generic for bodies without a profile).
    profile: &'static Model,
    props: HashMap<u16, PropState>,
    pending: VecDeque<PendingObject>,
    opts: Options,
    live_view: bool,
    lv_started: Option<Instant>,
    last_event_poll: Instant,
    last_keepalive: Instant,
    busy: bool,
    shutdown_warning: bool,
}

impl Camera {
    /// Connect over USB (first Canon found, or the given serial number). On Windows always through
    /// Windows' own camera driver (WPD): no driver swap.
    #[cfg(feature = "usb")]
    pub fn open_usb(serial: Option<&str>, opts: Options) -> Result<Camera> {
        #[cfg(windows)]
        let t = crate::transport::wpd::WpdTransport::open(serial)?;
        #[cfg(not(windows))]
        let t = crate::transport::usb::UsbTransport::open(serial)?;
        Camera::open(Box::new(t), opts)
    }

    /// Connect over Wi-Fi to a camera in "Connect to EOS Utility" mode.
    pub fn open_wifi(host: &str, opts: Options) -> Result<Camera> {
        let name = crate::host_name();
        let t = crate::transport::ptpip::PtpIpTransport::connect(
            host,
            crate::transport::ptpip::guid_from(&name),
            &name,
        )?;
        Camera::open(Box::new(t), opts)
    }

    /// The built-in simulated camera (an R100 unless [`crate::transport::sim::set_default_model`]
    /// says otherwise), for developing without hardware.
    #[cfg(feature = "sim")]
    pub fn open_sim(opts: Options) -> Result<Camera> {
        Camera::open_sim_model(crate::transport::sim::default_model(), opts)
    }

    /// The simulated camera pretending to be this body.
    #[cfg(feature = "sim")]
    pub fn open_sim_model(model: crate::transport::sim::SimModel, opts: Options) -> Result<Camera> {
        if crate::transport::sim::fault::get() == crate::transport::sim::fault::Fault::Unplugged {
            return Err(Error::NotFound("simulated camera unplugged".into()));
        }
        Camera::open(
            Box::new(crate::transport::sim::SimTransport::with_model(model)),
            opts,
        )
    }

    pub fn open(mut t: Box<dyn Transport>, opts: Options) -> Result<Camera> {
        // (longer than usual: a camera that was just moved to another driver can take a moment)
        let r = match t.transaction(op::GET_DEVICE_INFO, &[], DataPhase::In, T_FIRST) {
            // a camera left in the middle of something (by Windows' driver, or a program that was
            // killed) answers nothing until it is reset
            Err(e @ (Error::Timeout(_) | Error::Usb(_) | Error::Protocol(_))) if t.recover() => {
                log::warn!("the camera did not answer ({e}); reset the USB link, trying again");
                t.transaction(op::GET_DEVICE_INFO, &[], DataPhase::In, T_FIRST)?
            }
            other => other?,
        }
        .check("GetDeviceInfo")?;
        let info = DeviceInfo::parse(&r.data)?;
        log::info!(
            "camera: {} {} (firmware {}, serial {})",
            info.manufacturer,
            info.model,
            info.device_version,
            info.serial_number
        );
        if info.vendor_extension_id != ptp::VENDOR_CANON
            && !info.manufacturer.to_lowercase().contains("canon")
        {
            return Err(Error::Unsupported(format!(
                "{} is not a Canon camera",
                info.model
            )));
        }
        if !info.supports(op::EOS_GET_EVENT) {
            return Err(Error::Unsupported(format!(
                "{} does not speak the Canon EOS protocol",
                info.model
            )));
        }
        let profile = models::identify(&info.model);
        if !profile.is_generic() {
            log::info!(
                "{} profile ({:?}){}{}",
                profile.name,
                profile.confidence,
                if profile.notes.is_empty() { "" } else { "; " },
                profile.notes
            );
        } else if models::is_eos_r(&info.model) {
            log::warn!(
                "{}: no profile for this EOS R body yet; using the generic EOS R profile (only the R100 and R50 are known)",
                info.model
            );
        } else {
            log::warn!(
                "{} has not been tested with obscura; using the generic Canon EOS profile",
                info.model
            );
        }

        if !t.owns_session() {
            let mut r = t.transaction(op::OPEN_SESSION, &[1], DataPhase::None, T_SHORT)?;
            if r.code == rc::SESSION_ALREADY_OPEN {
                // A previous program crashed without closing; start over.
                let _ = t.transaction(op::CLOSE_SESSION, &[], DataPhase::None, T_SHORT);
                t.reset_transaction_id();
                r = t.transaction(op::OPEN_SESSION, &[1], DataPhase::None, T_SHORT)?;
            }
            r.check("OpenSession")?;
        }

        let now = Instant::now();
        let mut cam = Camera {
            t,
            info,
            profile,
            props: HashMap::new(),
            pending: VecDeque::new(),
            opts,
            live_view: false,
            lv_started: None,
            last_event_poll: now,
            last_keepalive: now,
            busy: false,
            shutdown_warning: false,
        };
        cam.prepare_remote()?;
        Ok(cam)
    }

    /// Put the camera into PC-controlled mode and read every property.
    fn prepare_remote(&mut self) -> Result<()> {
        self.op(op::EOS_SET_REMOTE_MODE, &[1], "SetRemoteMode")?;
        self.op(op::EOS_SET_EVENT_MODE, &[1], "SetEventMode")?;
        if self.info.supports(op::EOS_SET_REQUEST_OLC_INFO_GROUP) {
            let _ = self.raw(op::EOS_SET_REQUEST_OLC_INFO_GROUP, &[0x1fff]);
        }
        self.poll_events()?;
        if self.info.supports(op::EOS_REQUEST_DEVICE_PROP_VALUE) {
            for c in [
                code::OWNER,
                code::ARTIST,
                code::COPYRIGHT,
                code::SERIAL_NUMBER,
            ] {
                let _ = self.raw(op::EOS_REQUEST_DEVICE_PROP_VALUE, &[c as u32]);
            }
        }
        // Newer bodies send the property list in several batches (up to ~2 s; a body that has
        // sent both already, like the R100, goes on at once).
        for _ in 0..40 {
            self.poll_events()?;
            if self.props.contains_key(&code::EVF_OUTPUT_DEVICE)
                && self.props.contains_key(&code::CAPTURE_DESTINATION)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // A body that won't take "save to computer" right now (card/menu state, an R50 that
        // refuses the write) still connects: live view and settings work, and a shot that goes to
        // the card is fetched from there.
        if let Err(e) = self.apply_destination() {
            if e.is_fatal() {
                return Err(e);
            }
            log::warn!("could not set where photos are saved: {e}");
        }
        if let Err(e) = self.apply_photo_size() {
            log::warn!("could not set the image quality: {e}");
        }
        self.poll_events()?;
        Ok(())
    }

    /// Change which JPEG the camera makes (also applied again on every connect).
    pub fn set_photo_size(&mut self, size: PhotoSize) -> Result<()> {
        self.opts.photo_size = size;
        self.apply_photo_size()
    }

    fn apply_destination(&mut self) -> Result<()> {
        if !self.props.contains_key(&code::CAPTURE_DESTINATION) {
            return Ok(());
        }
        let want = match self.opts.save_to {
            SaveTo::Computer => props::DEST_PC,
            SaveTo::Card => self
                .props
                .get(&code::CAPTURE_DESTINATION)
                .and_then(|p| p.allowed.iter().copied().find(|v| *v != props::DEST_PC))
                .unwrap_or(props::DEST_CARD),
        };
        if self.prop_u32(code::CAPTURE_DESTINATION) != Some(want) {
            self.set_raw(code::CAPTURE_DESTINATION, want)?;
        }
        if want == props::DEST_PC {
            self.tell_free_space()?;
            // Some bodies take a moment before they accept shots to the PC.
            let start = Instant::now();
            while self.prop_u32(code::AVAILABLE_SHOTS) == Some(0)
                && start.elapsed() < Duration::from_secs(2)
            {
                std::thread::sleep(Duration::from_millis(50));
                self.poll_events()?;
            }
        }
        Ok(())
    }

    /// Tell the camera the computer has plenty of room (needed for "save to computer").
    fn tell_free_space(&mut self) -> Result<()> {
        let r = self.raw(op::EOS_PC_HDD_CAPACITY, &[0x0fff_ffff, 0x1000, 1])?;
        if r.code != rc::OK && r.code != rc::DEVICE_BUSY {
            log::warn!("PCHDDCapacity: {}", ptp::response_name(r.code));
        }
        Ok(())
    }

    /// Set the image quality the options ask for (S1 / L Fine), unless they say to leave it alone.
    fn apply_photo_size(&mut self) -> Result<()> {
        if !self.opts.best_quality {
            return Ok(());
        }
        let Some(p) = self.props.get(&code::IMAGE_FORMAT) else {
            return Ok(());
        };
        let current = props::parse_quality(&p.raw)
            .map(|q| q.0)
            .unwrap_or_default();
        if !p.qualities.is_empty() && !p.qualities.iter().any(|q| q.len() == 1 && q[0].kind == 1) {
            log::warn!(
                "the camera offers no JPEG-only image quality{}; photos may not be JPEGs",
                if self.profile.heif {
                    " (is HDR PQ shooting on? turn it off in the camera's menu)"
                } else {
                    ""
                }
            );
        }
        let order = self.profile.small_order();
        let Some(want) = props::pick_quality_for(
            &p.qualities,
            &current,
            self.opts.photo_size,
            order.as_deref(),
        ) else {
            return Ok(());
        };
        log::info!(
            "image quality {} -> {} (photo size {:?})",
            props::quality_label(&current),
            props::quality_label(&want),
            self.opts.photo_size
        );
        self.set_quality(&want)
    }

    // ---------- plumbing ----------

    fn raw(&mut self, code: u16, params: &[u32]) -> Result<Response> {
        self.t.transaction(code, params, DataPhase::None, T_SHORT)
    }

    fn op(&mut self, code: u16, params: &[u32], name: &'static str) -> Result<Response> {
        self.raw(code, params)?.check(name)
    }

    /// Fetch and apply pending camera events.
    pub fn poll_events(&mut self) -> Result<Vec<Event>> {
        let r = self
            .t
            .transaction(op::EOS_GET_EVENT, &[], DataPhase::In, T_SHORT)?
            .check("GetEvent")?;
        self.last_event_poll = Instant::now();
        let evs = events::parse(&r.data);
        for e in &evs {
            match e {
                Event::PropValue { code, raw } => {
                    self.props.entry(*code).or_default().raw = raw.clone();
                }
                Event::Allowed {
                    code,
                    values,
                    qualities,
                } => {
                    let p = self.props.entry(*code).or_default();
                    p.allowed = values.clone();
                    p.qualities = qualities.clone();
                }
                Event::ObjectTransfer {
                    handle,
                    format,
                    size,
                    name,
                } => self.pending.push_back(PendingObject {
                    handle: *handle,
                    format: *format,
                    size: *size,
                    name: name.clone(),
                    in_ram: true,
                }),
                Event::ObjectAdded {
                    handle,
                    format,
                    size,
                    name,
                    ..
                } => {
                    // folders are reported too (format 0x3001)
                    if *format != 0x3001 {
                        self.pending.push_back(PendingObject {
                            handle: *handle,
                            format: *format,
                            size: *size,
                            name: name.clone(),
                            in_ram: false,
                        })
                    }
                }
                Event::CameraStatus(s) => self.busy = *s == 1,
                Event::WillShutdown => {
                    self.shutdown_warning = true;
                    let _ = self.raw(op::EOS_KEEP_DEVICE_ON, &[]);
                }
                _ => {}
            }
        }
        Ok(evs)
    }

    /// Call regularly (every few seconds) when idle: polls events and keeps the camera awake.
    pub fn tick(&mut self) -> Result<()> {
        if self.last_event_poll.elapsed() > Duration::from_millis(500) {
            self.poll_events()?;
        }
        self.discard_pending();
        self.keep_awake()
    }

    fn keep_awake(&mut self) -> Result<()> {
        if self.last_keepalive.elapsed() > Duration::from_secs(20) {
            if self.info.supports(op::EOS_KEEP_DEVICE_ON) {
                self.op(op::EOS_KEEP_DEVICE_ON, &[], "KeepDeviceOn")?;
            }
            self.last_keepalive = Instant::now();
        }
        Ok(())
    }

    /// Photos nobody asked for (the shutter button pressed on the camera, the second file of a
    /// RAW+JPEG shot that came late, a shot from an AF retry): the camera keeps photos meant for
    /// the computer in its own memory until they are collected, and stops shooting once that is
    /// full. Let them go.
    fn discard_pending(&mut self) {
        while let Some(o) = self.pending.pop_front() {
            if o.in_ram {
                log::info!("letting go of a photo nobody asked for ({})", o.name);
                let _ = self.raw(op::EOS_TRANSFER_COMPLETE, &[o.handle]);
            }
        }
    }

    // ---------- information ----------

    pub fn info(&self) -> &DeviceInfo {
        &self.info
    }
    /// The camera's model name ("Canon EOS R50"), as the camera itself reports it.
    pub fn model(&self) -> &str {
        if self.info.model.trim().is_empty() {
            self.profile.name
        } else {
            &self.info.model
        }
    }
    /// What is known about this body.
    pub fn profile(&self) -> &'static Model {
        self.profile
    }
    pub fn link(&self) -> LinkKind {
        self.t.kind()
    }
    pub fn link_description(&self) -> String {
        self.t.describe()
    }
    pub fn options(&self) -> &Options {
        &self.opts
    }
    pub fn is_live_view(&self) -> bool {
        self.live_view
    }
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn prop_u32(&self, c: u16) -> Option<u32> {
        let p = self.props.get(&c)?;
        decode_num(props::wire_for(c), &p.raw)
    }

    /// Battery level text ("100%", "50%", ...) if known.
    pub fn battery(&self) -> Option<String> {
        self.get(props::by_code(code::BATTERY)?.key)
            .ok()
            .map(|s| s.value)
    }
    pub fn shots_left(&self) -> Option<u32> {
        self.prop_u32(code::AVAILABLE_SHOTS)
    }

    // ---------- settings ----------

    /// Every setting the camera reported, known ones first.
    pub fn settings(&self) -> Vec<Setting> {
        let mut out: Vec<Setting> = props::DEFS
            .iter()
            .filter(|d| self.props.contains_key(&d.code) && d.wire != WireType::Opaque)
            .map(|d| self.describe(d.code))
            .collect();
        let mut extra: Vec<u16> = self
            .props
            .keys()
            .copied()
            .filter(|c| props::by_code(*c).is_none())
            .collect();
        extra.sort();
        out.extend(extra.into_iter().map(|c| self.describe(c)));
        out
    }

    pub fn get(&self, key: &str) -> Result<Setting> {
        let c = resolve_code(key)?;
        if !self.props.contains_key(&c) {
            return Err(Error::UnknownSetting(key.into()));
        }
        Ok(self.describe(c))
    }

    fn describe(&self, c: u16) -> Setting {
        let st = self.props.get(&c).cloned().unwrap_or_default();
        let def = props::by_code(c);
        let wire = props::wire_for(c);
        let (value, raw) = value_text(def, wire, &st.raw);
        let options = if wire == WireType::ImageFormat {
            st.qualities
                .iter()
                .map(|q| props::quality_label(q))
                .collect()
        } else {
            let mut seen = Vec::new();
            for v in &st.allowed {
                let l = num_label(def, *v);
                if !seen.contains(&l) {
                    seen.push(l);
                }
            }
            seen
        };
        Setting {
            key: def
                .map(|d| d.key.to_owned())
                .unwrap_or_else(|| format!("0x{c:04x}")),
            name: def
                .map(|d| d.name.to_owned())
                .unwrap_or_else(|| format!("Property 0x{c:04X}")),
            code: c,
            group: def.map(|d| d.group).unwrap_or(props::Group::Camera),
            value,
            raw,
            writable: def.map(|d| d.writable).unwrap_or(!st.allowed.is_empty()),
            options,
        }
    }

    /// Change a setting by its key ("iso", "shutter", "camera.fnumber" ...) and
    /// a value as text ("400", "1/125", "f/5.6", "L Fine JPEG", "0x58").
    pub fn set(&mut self, key: &str, value: &str) -> Result<Setting> {
        let c = resolve_code(key)?;
        let def = props::by_code(c);
        if def.is_some_and(|d| !d.writable) {
            return Err(Error::ReadOnly(key.into()));
        }
        let st = self.props.get(&c).cloned().unwrap_or_default();
        let wire = props::wire_for(c);
        match wire {
            WireType::ImageFormat => {
                let want = norm(value);
                let q = st
                    .qualities
                    .iter()
                    .find(|q| norm(&props::quality_label(q)) == want)
                    .cloned()
                    .ok_or_else(|| Error::InvalidValue {
                        setting: key.into(),
                        value: value.into(),
                        valid: st
                            .qualities
                            .iter()
                            .map(|q| props::quality_label(q))
                            .collect::<Vec<_>>()
                            .join(", "),
                    })?;
                self.set_quality(&q)?;
            }
            WireType::Str => self.set_string(c, value)?,
            WireType::Opaque => return Err(Error::ReadOnly(key.into())),
            _ => {
                let v =
                    match_value(def, &st.allowed, value).ok_or_else(|| Error::InvalidValue {
                        setting: key.into(),
                        value: value.into(),
                        valid: self.describe(c).options.join(", "),
                    })?;
                self.set_raw(c, v)?;
            }
        }
        // read back what the camera made of it
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(40));
            self.poll_events()?;
        }
        Ok(self.describe(c))
    }

    /// Set a numeric property to a raw value.
    pub fn set_raw(&mut self, c: u16, v: u32) -> Result<()> {
        let mut d = Vec::with_capacity(12);
        d.extend_from_slice(&12u32.to_le_bytes());
        d.extend_from_slice(&(c as u32).to_le_bytes());
        d.extend_from_slice(&v.to_le_bytes());
        self.send_prop(c, &d)?;
        let width = match props::wire_for(c) {
            WireType::U8 | WireType::I8 => 1,
            WireType::U16 => 2,
            _ => 4,
        };
        self.props.entry(c).or_default().raw = v.to_le_bytes()[..width].to_vec();
        Ok(())
    }

    fn set_string(&mut self, c: u16, s: &str) -> Result<()> {
        let s: String = s
            .chars()
            .filter(|ch| ch.is_ascii() && !ch.is_ascii_control())
            .take(63)
            .collect();
        let mut d = Vec::new();
        d.extend_from_slice(&((8 + s.len() + 1) as u32).to_le_bytes());
        d.extend_from_slice(&(c as u32).to_le_bytes());
        d.extend_from_slice(s.as_bytes());
        d.push(0);
        self.send_prop(c, &d)?;
        let mut raw = s.into_bytes();
        raw.push(0);
        self.props.entry(c).or_default().raw = raw;
        Ok(())
    }

    fn set_quality(&mut self, q: &[props::QualityPart]) -> Result<()> {
        let enc = props::encode_quality(q);
        let mut d = Vec::new();
        d.extend_from_slice(&((8 + enc.len()) as u32).to_le_bytes());
        d.extend_from_slice(&(code::IMAGE_FORMAT as u32).to_le_bytes());
        d.extend_from_slice(&enc);
        self.send_prop(code::IMAGE_FORMAT, &d)?;
        self.props.entry(code::IMAGE_FORMAT).or_default().raw = enc;
        Ok(())
    }

    fn send_prop(&mut self, c: u16, data: &[u8]) -> Result<()> {
        // The camera says "busy" while it is still applying the last change.
        let mut tries = 0;
        loop {
            let r = self.t.transaction(
                op::EOS_SET_DEVICE_PROP_VALUE_EX,
                &[],
                DataPhase::Out(data),
                T_SHORT,
            )?;
            if r.code == rc::DEVICE_BUSY && tries < 20 {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
                let _ = self.poll_events();
                continue;
            }
            if r.code == rc::OK {
                return Ok(());
            }
            let name = props::by_code(c).map(|d| d.key).unwrap_or("setting");
            if r.code == 0x201D || r.code == 0x200A || r.code == rc::CANON_OPERATION_REFUSED {
                return Err(Error::ReadOnly(name.into()));
            }
            return Err(Error::Response {
                op: "SetDevicePropValue",
                code: r.code,
            });
        }
    }

    // ---------- shooting ----------

    /// Run autofocus once (half press and release).
    pub fn autofocus(&mut self) -> Result<()> {
        if self.info.supports(op::EOS_REMOTE_RELEASE_ON) {
            let r =
                self.t
                    .transaction(op::EOS_REMOTE_RELEASE_ON, &[1, 0], DataPhase::None, T_LONG)?;
            // let go of the button even when focusing failed: a camera left half-pressed refuses
            // the next shot
            if !r.ok() {
                let _ = self.raw(op::EOS_REMOTE_RELEASE_OFF, &[1]);
                return Err(release_error(r.code));
            }
            let _ = self.poll_events();
            self.op(op::EOS_REMOTE_RELEASE_OFF, &[1], "half release")?;
        } else {
            self.op(op::EOS_DO_AF, &[], "DoAf")?;
        }
        Ok(())
    }

    /// Press the real shutter and return the full-resolution photo.
    pub fn capture(&mut self) -> Result<Photo> {
        let started = Instant::now();
        self.poll_events_or_busy()?;
        self.discard_pending();

        // wait for a previous shot to finish writing
        let t0 = Instant::now();
        while self.busy && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
            self.poll_events_or_busy()?;
        }
        if self.opts.save_to == SaveTo::Computer && self.shots_left().is_some_and(|n| n < 100) {
            self.tell_free_space()?;
        }

        let manual_focus = self.prop_u32(code::FOCUS_MODE) == Some(3);
        let t_prep = started.elapsed();
        let t_rel = Instant::now();
        let mut with_af = !manual_focus;
        match self.release(with_af, true) {
            // the half press says it could not focus (a camera's own code): the photo without focusing
            // is better than none. Not for a closed lens, a low battery or a full card.
            Err(Error::Response { code, .. }) if with_af && self.opts.shoot_on_af_fail => {
                log::warn!("the shutter with AF was refused (0x{code:04X}); shooting without AF");
                with_af = false;
                self.release(false, true)?;
            }
            r => r?,
        }
        let t_release = t_rel.elapsed();
        let t_wait = Instant::now();
        let exposure = self.exposure_time();
        let wait = Duration::from_millis(if with_af { 3000 } else { 6000 }) + exposure;
        let mut got = self.wait_for_object(wait)?;

        if got.is_none() && with_af && self.opts.shoot_on_af_fail {
            log::warn!("no photo after AF press (probably could not focus); shooting without AF");
            self.release(false, false)?;
            got = self.wait_for_object(Duration::from_secs(6) + exposure)?;
        }
        let Some(first) = got else {
            return Err(Error::Capture(
                "the camera did not take a picture (focus failed, lens cap on, or the camera is in playback/menu)".into(),
            ));
        };

        // RAW+JPEG gives two files; collect the second one too. A one-file quality (JPEG only, the
        // default) doesn't wait for a second file that never comes: that cost 400 ms on every photo.
        // Quality not known: wait as before.
        let files = self
            .props
            .get(&code::IMAGE_FORMAT)
            .and_then(|p| props::parse_quality(&p.raw))
            .map_or(2, |q| q.0.len());
        let t_photo = t_wait.elapsed();
        let t_more = Instant::now();
        let mut objs = vec![first];
        objs.extend(self.pending.drain(..));
        let t1 = Instant::now();
        while objs.len() < files && t1.elapsed() < Duration::from_millis(400) {
            self.poll_events_or_busy()?;
            objs.extend(self.pending.drain(..));
            if objs.len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        let t_second = t_more.elapsed();
        let t_dl = Instant::now();
        let mut jpeg: Option<(PendingObject, Vec<u8>)> = None;
        let mut raw: Option<(PendingObject, Vec<u8>)> = None;
        let mut downloaded = 0usize;
        let mut objs = objs.into_iter();
        while let Some(o) = objs.next() {
            let data = match self.download(&o) {
                Ok(d) => d,
                Err(e) => {
                    // the other file of a RAW+JPEG pair would stay in the camera's memory
                    if !e.is_fatal() {
                        self.pending.extend(objs);
                        self.discard_pending();
                    }
                    return Err(e);
                }
            };
            downloaded += data.len();
            if o.format == FORMAT_JPEG || data.starts_with(&[0xFF, 0xD8]) {
                jpeg = Some((o, data));
            } else if raw.is_none() {
                raw = Some((o, data));
            }
        }
        let t_download = t_dl.elapsed();
        let mut raw_data = None;
        let (o, data) = match (jpeg, raw) {
            (Some(j), r) => {
                raw_data = r.map(|r| r.1);
                j
            }
            // RAW (or HEIF) only: hand it back as the main file
            (None, Some(r)) => r,
            (None, None) => return Err(Error::Capture("empty download".into())),
        };
        let (width, height) = jpeg_size(&data).unwrap_or((0, 0));
        // the camera's own file name (IMG_1234.JPG); some cameras/firmwares send junk here over the
        // Windows camera driver, so only a clean name is kept
        let name = clean_file_name(&o.name).unwrap_or_else(|| {
            format!(
                "capture_{}.{}",
                unix_time(),
                match o.format {
                    FORMAT_JPEG => "jpg",
                    // HEIF: format code as the R50 lists it (not confirmed on a real body)
                    0xB10B => "hif",
                    0xB108 => "cr3",
                    _ => "bin",
                }
            )
        });
        log::info!(
            "captured {name}: {width}x{height}, {} KB in {:?}",
            data.len() / 1024,
            started.elapsed()
        );
        log::info!(
            "capture timing: prepare {} ms, release {} ms, wait for photo {} ms, second file {} ms, download {} KB in {} ms ({:.1} MB/s), total {} ms",
            t_prep.as_millis(),
            t_release.as_millis(),
            t_photo.as_millis(),
            t_second.as_millis(),
            downloaded / 1024,
            t_download.as_millis(),
            downloaded as f64 / 1_048_576.0 / t_download.as_secs_f64().max(0.001),
            started.elapsed().as_millis()
        );
        Ok(Photo {
            data,
            name,
            format: o.format,
            width,
            height,
            raw: raw_data,
            took: started.elapsed(),
        })
    }

    /// [`Camera::poll_events`] around a shot: a camera too busy to answer has no news yet. (Giving up
    /// there lost the photo that was just taken.)
    fn poll_events_or_busy(&mut self) -> Result<()> {
        match self.poll_events() {
            Ok(_) | Err(Error::Busy) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Press the shutter button all the way and let go. `first`: no shot of this capture is under way
    /// yet, so a photo that turns up before the full press is an older one.
    fn release(&mut self, with_af: bool, first: bool) -> Result<()> {
        let start = Instant::now();
        loop {
            match self.release_once(with_af, first) {
                Err(Error::Busy) if start.elapsed() < BUSY_RELEASE => {
                    std::thread::sleep(Duration::from_millis(100));
                    self.poll_events_or_busy()?;
                }
                r => return r,
            }
        }
    }

    fn release_once(&mut self, with_af: bool, first: bool) -> Result<()> {
        if !self.info.supports(op::EOS_REMOTE_RELEASE_ON) {
            let r = self
                .t
                .transaction(op::EOS_REMOTE_RELEASE, &[], DataPhase::None, T_LONG)?
                .check("RemoteRelease")?;
            return match r.params.first().copied().unwrap_or(0) {
                0 => Ok(()),
                1 => Err(Error::Capture("could not focus".into())),
                7 => Err(Error::Capture("memory card full".into())),
                8 => Err(Error::Capture("memory card is locked".into())),
                n => Err(Error::Capture(format!("release refused ({n})"))),
            };
        }
        let no_af = if with_af { 0 } else { 1 };
        // Half press: the call returns once focusing finished (or failed).
        let r = self.t.transaction(
            op::EOS_REMOTE_RELEASE_ON,
            &[1, no_af],
            DataPhase::None,
            T_LONG,
        )?;
        if !r.ok() {
            let _ = self.raw(op::EOS_REMOTE_RELEASE_OFF, &[1]);
            return Err(release_error(r.code));
        }
        let _ = self.poll_events();
        if first {
            // a photo of an earlier shot that arrived only now (its capture had given up): handed out as
            // this one, the guest would get another pose, or another guest
            self.discard_pending();
        }
        // Full press, then let go of both stages.
        let r = self.t.transaction(
            op::EOS_REMOTE_RELEASE_ON,
            &[2, no_af],
            DataPhase::None,
            T_LONG,
        )?;
        let full_ok = r.ok();
        let _ = self.raw(op::EOS_REMOTE_RELEASE_OFF, &[2]);
        let _ = self.raw(op::EOS_REMOTE_RELEASE_OFF, &[1]);
        if !full_ok {
            return Err(release_error(r.code));
        }
        Ok(())
    }

    fn wait_for_object(&mut self, timeout: Duration) -> Result<Option<PendingObject>> {
        let start = Instant::now();
        let (first, longest) = self.t.event_poll_ms();
        let mut delay = first;
        loop {
            self.poll_events_or_busy()?;
            if let Some(o) = self.pending.pop_front() {
                return Ok(Some(o));
            }
            if start.elapsed() > timeout {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(delay));
            delay = (delay + first.max(5)).min(longest);
        }
    }

    fn exposure_time(&self) -> Duration {
        let Some(v) = self.prop_u32(code::SHUTTER_SPEED) else {
            return Duration::ZERO;
        };
        let secs = props::label(props::SHUTTER, v)
            .and_then(label_number)
            .unwrap_or(0.0);
        Duration::from_secs_f64(secs.clamp(0.0, 60.0))
    }

    fn download(&mut self, o: &PendingObject) -> Result<Vec<u8>> {
        let r = self.download_inner(o);
        if o.in_ram && !matches!(&r, Err(e) if e.is_fatal()) {
            // frees the camera's buffer; without this it stops after a few shots (also after a
            // download that failed half way, or the next shots fail too)
            let _ = self.raw(op::EOS_TRANSFER_COMPLETE, &[o.handle]);
        }
        r
    }

    fn download_inner(&mut self, o: &PendingObject) -> Result<Vec<u8>> {
        let mut size = o.size;
        if size == 0 {
            if let Ok(r) =
                self.t
                    .transaction(op::GET_OBJECT_INFO, &[o.handle], DataPhase::In, T_SHORT)
            {
                if r.ok() {
                    size = ptp::u32_at(&r.data, 8) as u64;
                }
            }
        }
        let partial = if self.info.supports(op::GET_PARTIAL_OBJECT) {
            Some(op::GET_PARTIAL_OBJECT)
        } else if self.info.supports(op::EOS_GET_PARTIAL_OBJECT) {
            Some(op::EOS_GET_PARTIAL_OBJECT)
        } else {
            None
        };
        let mut data = Vec::with_capacity(size as usize);
        let mut chunk = self.t.download_chunk().max(64 << 10);
        let mut busy_since: Option<Instant> = None;
        let mut empty = 0;
        match partial {
            Some(opc) => loop {
                let off = data.len() as u32;
                let want = if size > 0 {
                    (size as u32).saturating_sub(off).min(chunk)
                } else {
                    chunk
                };
                if size > 0 && want == 0 {
                    break;
                }
                let r = self
                    .t
                    .transaction(opc, &[o.handle, off, want], DataPhase::In, T_LONG)?;
                if !r.ok() && chunk > DOWNLOAD_CHUNK && r.code != rc::DEVICE_BUSY {
                    // a camera that wants smaller pieces: the classic 1 MB ones
                    log::warn!(
                        "GetPartialObject of {} KB refused (0x{:04X}); downloading in 1 MB pieces",
                        want / 1024,
                        r.code
                    );
                    chunk = DOWNLOAD_CHUNK;
                    continue;
                }
                // busy for a moment: the photo is still there, ask again
                if r.code == rc::DEVICE_BUSY
                    && busy_since.get_or_insert_with(Instant::now).elapsed() < BUSY_DOWNLOAD
                {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let r = r.check("GetPartialObject")?;
                busy_since = None;
                let n = r.data.len();
                if data.is_empty() {
                    // (the whole file in one piece: no copy)
                    data = r.data;
                } else {
                    data.extend_from_slice(&r.data);
                }
                if n == want as usize {
                    empty = 0;
                    continue;
                }
                // less than asked: the end when the size is not known; else the driver or the cable cut
                // this piece short, and the rest is asked for from where it stopped
                if size == 0 {
                    break;
                }
                empty = if n == 0 { empty + 1 } else { 0 };
                if empty >= EMPTY_PIECES {
                    break;
                }
                log::warn!(
                    "photo piece cut short ({n} of {want} bytes at {off}); asking for the rest"
                );
            },
            None => {
                let r = self
                    .t
                    .transaction(
                        op::GET_OBJECT,
                        &[o.handle],
                        DataPhase::In,
                        Duration::from_secs(60),
                    )?
                    .check("GetObject")?;
                data = r.data;
            }
        }
        if data.is_empty() {
            return Err(Error::Capture("camera sent an empty file".into()));
        }
        // half a photo is no photo (it would be printed with its lower part grey). A size the camera
        // got wrong is fine as long as the JPEG has its end.
        if (data.len() as u64) < size && data.starts_with(&[0xFF, 0xD8]) && !jpeg_ends(&data) {
            return Err(Error::Capture(format!(
                "the photo arrived incomplete ({} of {size} bytes)",
                data.len()
            )));
        }
        Ok(data)
    }

    // ---------- live view ----------

    pub fn start_live_view(&mut self) -> Result<()> {
        if self.live_view {
            return Ok(());
        }
        if self.prop_u32(code::EVF_MODE) != Some(1) {
            match self.set_raw(code::EVF_MODE, 1) {
                Ok(()) | Err(Error::Busy) => {}
                Err(e) => return Err(e),
            }
        }
        let cur = self.prop_u32(code::EVF_OUTPUT_DEVICE).unwrap_or(1);
        let want = if self.opts.keep_camera_screen {
            cur | 2 | 1
        } else {
            2
        };
        if cur != want {
            self.set_raw(code::EVF_OUTPUT_DEVICE, want)?;
        }
        self.live_view = true;
        self.lv_started = Some(Instant::now());
        Ok(())
    }

    pub fn stop_live_view(&mut self) -> Result<()> {
        if !self.live_view {
            return Ok(());
        }
        self.live_view = false;
        self.set_raw(code::EVF_OUTPUT_DEVICE, 1)
    }

    /// One live view JPEG (about 960x640 on the R100 and R50), or None while the camera warms up.
    pub fn live_view_frame(&mut self) -> Result<Option<Vec<u8>>> {
        self.start_live_view()?;
        if self.last_event_poll.elapsed() > Duration::from_millis(1000) {
            // fewer interruptions between live view frames
            self.poll_events()?;
            self.discard_pending();
            self.keep_awake()?;
        }
        let r = self.t.transaction(
            op::EOS_GET_VIEWFINDER_DATA,
            &[0x0020_0000, 0, 0],
            DataPhase::In,
            T_SHORT,
        )?;
        match r.code {
            rc::OK => {}
            rc::CANON_NOT_READY | rc::DEVICE_BUSY => return Ok(None),
            c => {
                // the camera turned live view off (e.g. mode dial moved): restart next time
                if c == rc::CANON_OPERATION_REFUSED || c == rc::GENERAL_ERROR {
                    self.live_view = false;
                }
                return Err(Error::Response {
                    op: "GetViewFinderData",
                    code: c,
                });
            }
        }
        Ok(take_lv_jpeg(r.data))
    }

    /// Zoom live view: 1 (fit), 5 or 10.
    pub fn live_view_zoom(&mut self, factor: u32) -> Result<()> {
        self.op(op::EOS_ZOOM, &[factor], "Zoom").map(|_| ())
    }

    /// Focus on a point of the live view (0..1 from top-left).
    pub fn touch_af(&mut self, x: f32, y: f32) -> Result<()> {
        // coordinates are in sensor-ish units: the L size (6000x4000 on the R100 and R50)
        let (w, h) = self
            .profile
            .jpeg_pixels(0)
            .map_or((6000.0, 4000.0), |(w, h)| (w as f32, h as f32));
        self.op(
            op::EOS_TOUCH_AF_POSITION,
            &[
                1,
                (x.clamp(0.0, 1.0) * w) as u32,
                (y.clamp(0.0, 1.0) * h) as u32,
            ],
            "TouchAF",
        )
        .map(|_| ())
    }

    /// Leave remote mode cleanly so the camera works normally again.
    pub fn close(mut self) -> Result<()> {
        let _ = self.stop_live_view();
        let _ = self.raw(op::EOS_SET_REMOTE_MODE, &[0]);
        let _ = self.raw(op::EOS_SET_EVENT_MODE, &[0]);
        if !self.t.owns_session() {
            let _ = self.raw(op::CLOSE_SESSION, &[]);
        }
        Ok(())
    }
}

/// [`extract_lv_jpeg`] on a block we own: the JPEG is moved to the front, not copied out.
pub fn take_lv_jpeg(mut d: Vec<u8>) -> Option<Vec<u8>> {
    let mut o = 0;
    while o + 8 <= d.len() {
        let len = ptp::u32_at(&d, o) as usize;
        let ty = ptp::u32_at(&d, o + 4);
        // the picture's record is longer than what arrived: only a part of it came (a read cut
        // short). Shown, the lower part of the live picture was grey or garbage for a moment.
        if matches!(ty, 1 | 11)
            && len > 8
            && o + len > d.len()
            && d[o + 8..].starts_with(&[0xFF, 0xD8])
        {
            return None;
        }
        if len < 8 || o + len > d.len() {
            break;
        }
        if matches!(ty, 1 | 11) {
            d.truncate(o + len);
            d.drain(..o + 8);
            return Some(d);
        }
        o += len;
    }
    let start = d.windows(2).position(|w| w == [0xFF, 0xD8])?;
    d.drain(..start);
    Some(d)
}

/// Pull the JPEG out of a GetViewFinderData block (records of u32 len, u32 type, data).
pub fn extract_lv_jpeg(d: &[u8]) -> Option<Vec<u8>> {
    let mut o = 0;
    while o + 8 <= d.len() {
        let len = ptp::u32_at(d, o) as usize;
        let ty = ptp::u32_at(d, o + 4);
        if len < 8 || o + len > d.len() {
            break;
        }
        if matches!(ty, 1 | 11) {
            return Some(d[o + 8..o + len].to_vec());
        }
        o += len;
    }
    // some firmware sends the bare JPEG
    let start = d.windows(2).position(|w| w == [0xFF, 0xD8])?;
    Some(d[start..].to_vec())
}

fn release_error(code: u16) -> Error {
    match code {
        rc::DEVICE_BUSY => Error::Busy,
        rc::CANON_LENS_COVER_CLOSED => Error::Capture("lens cap / cover closed".into()),
        rc::CANON_LOW_BATTERY => Error::Capture("battery too low".into()),
        rc::CANON_CANNOT_MAKE_OBJECT => {
            Error::Capture("camera cannot save (card full or missing?)".into())
        }
        c => Error::Response {
            op: "shutter release",
            code: c,
        },
    }
}

fn resolve_code(key: &str) -> Result<u16> {
    if let Some(d) = props::by_key(key) {
        return Ok(d.code);
    }
    let k = key.trim().to_ascii_lowercase();
    k.strip_prefix("0x")
        .and_then(|h| u16::from_str_radix(h, 16).ok())
        .ok_or_else(|| Error::UnknownSetting(key.into()))
}

fn decode_num(wire: WireType, raw: &[u8]) -> Option<u32> {
    let b = |i: usize| raw.get(i).copied().unwrap_or(0);
    if raw.is_empty() {
        return None;
    }
    Some(match wire {
        WireType::U8 | WireType::I8 => b(0) as u32,
        WireType::U16 => u16::from_le_bytes([b(0), b(1)]) as u32,
        WireType::U32 | WireType::I32 => u32::from_le_bytes([b(0), b(1), b(2), b(3)]),
        _ => return None,
    })
}

fn num_label(def: Option<&PropDef>, v: u32) -> String {
    if let Some(l) = def.and_then(|d| d.labels).and_then(|t| props::label(t, v)) {
        return l.to_owned();
    }
    match def.map(|d| d.wire) {
        Some(WireType::I32) => (v as i32).to_string(),
        _ if def.is_none() => format!("0x{v:x}"),
        _ => v.to_string(),
    }
}

fn value_text(def: Option<&PropDef>, wire: WireType, raw: &[u8]) -> (String, Option<u32>) {
    match wire {
        WireType::Str => (ptp::cstr_at(raw, 0), None),
        WireType::ImageFormat => (
            props::parse_quality(raw)
                .map(|q| props::quality_label(&q.0))
                .unwrap_or_default(),
            None,
        ),
        WireType::Opaque => (raw.iter().map(|b| format!("{b:02x}")).collect(), None),
        _ => match decode_num(wire, raw) {
            Some(v) => (num_label(def, v), Some(v)),
            None => (String::new(), None),
        },
    }
}

fn norm(s: &str) -> String {
    let mut t = s.trim().to_lowercase();
    t.retain(|c| !c.is_whitespace());
    for p in ["iso", "f/", "f"] {
        if let Some(r) = t.strip_prefix(p) {
            if r.chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || c == '.')
            {
                t = r.to_owned();
            }
        }
    }
    t.retain(|c| !c.is_whitespace() && c != '"' && c != '\'' && c != '±');
    if t.len() > 1
        && t.ends_with('s')
        && t[..t.len() - 1]
            .chars()
            .all(|c| c.is_ascii_digit() || "/.".contains(c))
    {
        t.pop();
    }
    t
}

/// Numeric meaning of a label: "1/125" -> 0.008, "+1 1/3" -> 1.333, "30\"" -> 30, "5.6" -> 5.6.
pub fn label_number(l: &str) -> Option<f64> {
    let s = l
        .trim()
        .trim_end_matches('"')
        .trim_end_matches('s')
        .replace('±', "")
        .replace("f/", "");
    let s = s.trim();
    let (sign, s) = match s.strip_prefix('-') {
        Some(r) => (-1.0, r),
        None => (1.0, s.strip_prefix('+').unwrap_or(s)),
    };
    let mut total = 0.0;
    let mut any = false;
    for part in s.split_whitespace() {
        if let Some((a, b)) = part.split_once('/') {
            let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
            if b == 0.0 {
                return None;
            }
            total += a / b;
        } else {
            total += part.parse::<f64>().ok()?;
        }
        any = true;
    }
    any.then_some(sign * total)
}

/// Find the raw value for a text value, preferring values the camera currently allows.
fn match_value(def: Option<&PropDef>, allowed: &[u32], value: &str) -> Option<u32> {
    let want = norm(value);
    let labels = def.and_then(|d| d.labels).unwrap_or(&[]);
    let candidates: Vec<(u32, String)> = if allowed.is_empty() {
        labels.iter().map(|(v, l)| (*v, l.to_string())).collect()
    } else {
        allowed.iter().map(|v| (*v, num_label(def, *v))).collect()
    };
    // 1. exact label
    if let Some((v, _)) = candidates.iter().find(|(_, l)| norm(l) == want) {
        return Some(*v);
    }
    // 2. raw number ("0x58")
    if let Some(h) = want.strip_prefix("0x") {
        if let Ok(v) = u32::from_str_radix(h, 16) {
            return Some(v);
        }
    }
    // 3. numeric closeness ("1/125s", "-0.7", "5.6")
    if let Some(n) = label_number(value) {
        let best = candidates
            .iter()
            .filter_map(|(v, l)| label_number(l).map(|x| (*v, x)))
            .min_by(|a, b| (a.1 - n).abs().total_cmp(&(b.1 - n).abs()));
        if let Some((v, x)) = best {
            if (x - n).abs() <= (0.03 * n.abs()).max(0.05) {
                return Some(v);
            }
        }
        // free numeric properties (colour temperature, WB shift)
        if labels.is_empty() && allowed.is_empty() {
            return Some(n.round() as i64 as u32);
        }
        if labels.is_empty() && allowed.contains(&(n.round() as u32)) {
            return Some(n.round() as u32);
        }
    }
    None
}

/// True when a JPEG has its end marker (the camera may pad the file after it).
fn jpeg_ends(d: &[u8]) -> bool {
    let end = d.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    d[..end].ends_with(&[0xFF, 0xD9])
}

/// Width and height from a JPEG's SOF marker.
pub fn jpeg_size(d: &[u8]) -> Option<(u32, u32)> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 9 < d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) || m == 0xFF {
            i += if m == 0xFF { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let h = u16::from_be_bytes([d[i + 5], d[i + 6]]) as u32;
            let w = u16::from_be_bytes([d[i + 7], d[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + len;
    }
    None
}

fn unix_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(label_number("1/125"), Some(0.008));
        assert!((label_number("+1 1/3").unwrap() - 1.3333).abs() < 0.001);
        assert_eq!(label_number("30\""), Some(30.0));
        assert_eq!(label_number("-2/3"), Some(-2.0 / 3.0));
    }

    #[test]
    fn matching() {
        let iso = props::by_code(code::ISO);
        assert_eq!(match_value(iso, &[0, 0x48, 0x58], "ISO 400"), Some(0x58));
        assert_eq!(match_value(iso, &[0, 0x48, 0x58], "auto"), Some(0));
        assert_eq!(match_value(iso, &[0, 0x48, 0x58], "12800"), None);
        let tv = props::by_code(code::SHUTTER_SPEED);
        assert_eq!(match_value(tv, &[0x68, 0x70, 0x78], "1/125s"), Some(0x70));
        let av = props::by_code(code::APERTURE);
        assert_eq!(match_value(av, &[0x28, 0x30], "f/5.6"), Some(0x30));
        let ev = props::by_code(code::EXP_COMPENSATION);
        assert_eq!(match_value(ev, &[0xfb, 0, 3], "-0.7"), Some(0xfb));
        assert_eq!(match_value(ev, &[0xfb, 0, 3], "+0.3"), Some(3));
        let k = props::by_code(code::COLOR_TEMPERATURE);
        assert_eq!(match_value(k, &[], "5200"), Some(5200));
    }
}

/// A camera file name that is safe on every system: letters, digits, `_`, `-` and one dot
/// (e.g. `IMG_1234.JPG`), or `None` when the camera sent something unusable.
pub fn clean_file_name(name: &str) -> Option<String> {
    let name = name.trim_matches(char::from(0)).trim();
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    if stem.is_empty() || stem.contains('.') || ext.len() > 5 {
        return None;
    }
    Some(name.to_owned())
}

#[cfg(test)]
mod file_name_tests {
    use super::clean_file_name;
    #[test]
    fn keeps_normal_names() {
        assert_eq!(
            clean_file_name("IMG_0001.JPG").as_deref(),
            Some("IMG_0001.JPG")
        );
        assert_eq!(
            clean_file_name("IMG_0001.JPG\u{0}").as_deref(),
            Some("IMG_0001.JPG")
        );
        assert_eq!(
            clean_file_name("capture_17.cr3").as_deref(),
            Some("capture_17.cr3")
        );
    }
    #[test]
    fn drops_junk() {
        for bad in [
            "",
            "\u{1}\u{2}",
            "\u{fffd}\u{fffd}",
            "a/b.jpg",
            "..\\x.jpg",
            "C:x.jpg",
            "IMG?.JPG",
            "a b.jpg",
            ".jpg",
            "x.toolongext",
        ] {
            assert_eq!(clean_file_name(bad), None, "{bad:?}");
        }
    }
}
