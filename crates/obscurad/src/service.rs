//! The camera service: one thread owns the camera, keeps it connected,
//! streams live view on demand and runs captures and setting changes.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use obscura::{Camera, Error, Setting};
use serde::Serialize;

use crate::config::{Config, Connection};

/// Why a photo could not be taken, with the HTTP status a client gets for it.
#[derive(Debug, Clone)]
pub struct CaptureError {
    /// 503 camera not connected / lost, 409 busy, 504 no answer in time, 502 the camera did not
    /// take the picture (focus, lens cap, card ...)
    pub status: u16,
    pub message: String,
}

impl CaptureError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        CaptureError {
            status,
            message: message.into(),
        }
    }
    fn from_camera(e: &Error) -> Self {
        let status = if e.is_fatal() {
            503
        } else if matches!(e, Error::Busy) {
            409
        } else {
            502
        };
        CaptureError::new(status, e.to_string())
    }
}

impl std::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub struct CaptureReq {
    pub reply: Sender<Result<Captured, CaptureError>>,
    /// When the asker stops waiting: a capture still in the queue by then is dropped, not shot
    /// (no late surprise photo nobody gets).
    pub deadline: Instant,
    /// Set once the shutter is being pressed: the asker then waits for the photo even past the
    /// deadline (the photo is taken either way, and a client that gave up would shoot again).
    pub started: Arc<AtomicBool>,
}

impl CaptureReq {
    pub fn new(deadline: Instant) -> (CaptureReq, Receiver<Result<Captured, CaptureError>>) {
        let (reply, rx) = channel();
        (
            CaptureReq {
                reply,
                deadline,
                started: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }
}

/// How long a capture that already started may still take before the asker gives up anyway:
/// AF try + shot without AF + download, with room to spare.
const CAPTURE_RUNNING_GRACE: Duration = Duration::from_secs(30);
/// A camera call that takes longer than this means the camera link hangs (Windows' camera driver
/// has no time limit of its own). The longest legal call is a capture with a 60 s exposure.
const STUCK_AFTER: Duration = Duration::from_secs(180);
/// The same while no photo is being taken and the camera was fine: live view, settings and
/// focusing take a few seconds at the very most.
const STUCK_AFTER_READY: Duration = Duration::from_secs(60);
/// From here on a "ready" camera that doesn't answer is no longer shown as ready.
const SILENT_AFTER: Duration = Duration::from_secs(25);

pub enum Cmd {
    Capture(CaptureReq),
    Set(String, String, Sender<Result<Setting, String>>),
    Autofocus(Sender<Result<(), String>>),
    Reconnect,
    Configure(Box<Config>),
    /// Which JPEG the camera makes (the `photo_size` option); applied now and on every connect.
    PhotoSize(obscura::PhotoSize, Sender<Result<String, String>>),
}

#[derive(Clone)]
pub struct Captured {
    pub file_name: String,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: Arc<Vec<u8>>,
    pub took_ms: u64,
}

impl std::fmt::Debug for Captured {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} bytes)", self.file_name, self.bytes.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Searching,
    Connecting,
    Ready,
    Capturing,
}

#[derive(Debug, Clone, Serialize)]
pub struct LastCapture {
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub size_kb: usize,
    pub took_ms: u64,
    pub at: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub version: &'static str,
    pub state: State,
    pub message: String,
    pub model: String,
    pub link: String,
    pub serial: String,
    pub firmware: String,
    pub battery: String,
    pub shots_left: Option<u32>,
    pub quality: String,
    /// The photo size asked for: "small" (S1), "large" (L Fine) or "camera" (left alone).
    pub photo_size: &'static str,
    pub live_view: bool,
    pub live_view_fps: f32,
    /// How long the camera link takes to hand over one live view frame (ms, average of the last
    /// frames): high on Windows' own camera driver.
    pub live_view_read_ms: f32,
    pub frames: u64,
    pub captures: u64,
    pub failed_captures: u64,
    pub last_capture: Option<LastCapture>,
    pub last_error: String,
    pub connected_since: Option<u64>,
    pub started_at: u64,
    pub api: String,
    pub photos_dir: String,
    pub settings: Vec<Setting>,
}

pub struct Shared {
    pub status: Mutex<Status>,
    frame: Mutex<Option<(u64, Arc<Vec<u8>>)>>,
    frame_cv: Condvar,
    lv_demand: Mutex<Option<Instant>>,
    pub last_photo: Mutex<Option<Captured>>,
    /// number of the newest frame ever published (kept when the frame is cleared)
    newest_frame_no: AtomicU64,
    tx: Mutex<Sender<Cmd>>,
    /// ms since `born` when the camera thread last came round its loop (see `stuck`)
    heartbeat: AtomicU64,
    born: Instant,
}

impl Shared {
    pub fn send(&self, c: Cmd) {
        let _ = self.tx.lock().unwrap().send(c);
    }

    /// Ask for live view to keep running (any viewer calls this per frame).
    pub fn want_live_view(&self) {
        *self.lv_demand.lock().unwrap() = Some(Instant::now());
    }

    pub fn latest_frame(&self) -> Option<(u64, Arc<Vec<u8>>)> {
        self.frame.lock().unwrap().clone()
    }

    /// Wait for a frame newer than `after` (or any frame if None).
    pub fn next_frame(&self, after: Option<u64>, timeout: Duration) -> Option<(u64, Arc<Vec<u8>>)> {
        self.want_live_view();
        let g = self.frame.lock().unwrap();
        // a frame number from before a restart of the service (or from nowhere): the numbers
        // start again at 1, so waiting for one above it would show nothing for a long time
        let after = after.filter(|a| *a <= self.newest_frame_no.load(Ordering::Relaxed));
        let (g, _) = self
            .frame_cv
            .wait_timeout_while(g, timeout, |f| match (f, after) {
                (None, _) => true,
                (Some((n, _)), Some(a)) => *n <= a,
                (Some(_), None) => false,
            })
            .unwrap();
        g.clone().filter(|(n, _)| after.is_none_or(|a| *n > a))
    }

    pub fn capture_blocking(&self, timeout: Duration) -> Result<Captured, CaptureError> {
        let (req, rx) = CaptureReq::new(Instant::now() + timeout);
        let started = req.started.clone();
        self.send(Cmd::Capture(req));
        match rx.recv_timeout(timeout) {
            Ok(r) => r,
            // the shutter is already being pressed: wait for that photo instead of dropping it
            Err(RecvTimeoutError::Timeout) if started.load(Ordering::SeqCst) => {
                rx.recv_timeout(CAPTURE_RUNNING_GRACE).unwrap_or_else(|_| {
                    Err(CaptureError::new(
                        504,
                        "the camera did not finish the photo in time",
                    ))
                })
            }
            Err(RecvTimeoutError::Timeout) => Err(CaptureError::new(
                504,
                if self.stuck() {
                    "the camera is not answering (camera link stuck)".to_string()
                } else {
                    "capture timed out: the camera was busy".to_string()
                },
            )),
            Err(RecvTimeoutError::Disconnected) => {
                Err(CaptureError::new(503, "camera service stopped"))
            }
        }
    }

    /// True when the camera thread has been inside one camera call for far too long: the link
    /// to the camera hangs (only a restart of the service frees it).
    pub fn stuck(&self) -> bool {
        let limit = if self.status.lock().unwrap().state == State::Ready {
            STUCK_AFTER_READY
        } else {
            STUCK_AFTER
        };
        self.silent_for() > limit
    }

    /// How long the camera thread has been inside one camera call.
    fn silent_for(&self) -> Duration {
        let beat = Duration::from_millis(self.heartbeat.load(Ordering::Relaxed));
        self.born.elapsed().saturating_sub(beat)
    }

    fn beat(&self) {
        self.heartbeat
            .store(self.born.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    pub fn set_blocking(&self, key: &str, value: &str) -> Result<Setting, String> {
        let (tx, rx) = channel();
        self.send(Cmd::Set(key.into(), value.into(), tx));
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "camera did not answer".to_string())?
    }

    /// Change the photo size; answers with the camera's image quality (empty when not connected:
    /// it is set when the camera connects).
    pub fn set_photo_size_blocking(&self, size: obscura::PhotoSize) -> Result<String, String> {
        let (tx, rx) = channel();
        self.send(Cmd::PhotoSize(size, tx));
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "camera did not answer".to_string())?
    }

    pub fn status(&self) -> Status {
        silent(self.status.lock().unwrap().clone(), self.silent_for())
    }
}

/// The status with a camera that stopped answering said so: it stayed "ready" while its link hung, so
/// an app went on with it (and with its last live picture).
fn silent(mut s: Status, quiet: Duration) -> Status {
    if s.state == State::Ready && quiet > SILENT_AFTER {
        s.state = State::Searching;
        s.message = "The camera is not answering".into();
        s.live_view_fps = 0.0;
    }
    s
}

/// Watches for a camera link that hangs inside one call (Windows' camera driver can, when the
/// camera is pulled out mid-transfer): nothing but a restart frees it. `exit`: end the process so
/// whoever runs it (the app that started it) starts it again; otherwise only say so in the status.
pub fn watchdog(shared: Arc<Shared>, exit: bool) {
    let _ = std::thread::Builder::new()
        .name("watchdog".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            if !shared.stuck() {
                continue;
            }
            log::error!(
                "the camera has not answered for {} s (camera link stuck)",
                shared.silent_for().as_secs()
            );
            if exit {
                log::error!("restarting the camera service");
                std::process::exit(3);
            }
            let mut s = shared.status.lock().unwrap();
            s.message = "The camera link is stuck: unplug the camera, then restart Obscura".into();
            s.last_error = s.message.clone();
            drop(s);
            std::thread::sleep(Duration::from_secs(55));
        });
}

pub fn start(cfg: Config) -> Arc<Shared> {
    let (tx, rx) = channel();
    let shared = Arc::new(Shared {
        status: Mutex::new(Status {
            version: env!("CARGO_PKG_VERSION"),
            state: State::Searching,
            message: "Looking for the camera…".into(),
            model: String::new(),
            link: String::new(),
            serial: String::new(),
            firmware: String::new(),
            battery: String::new(),
            shots_left: None,
            quality: String::new(),
            photo_size: photo_size_name(&cfg.camera),
            live_view: false,
            live_view_fps: 0.0,
            live_view_read_ms: 0.0,
            frames: 0,
            captures: 0,
            failed_captures: 0,
            last_capture: None,
            last_error: String::new(),
            connected_since: None,
            started_at: now_unix(),
            api: format!(
                "http://{}:{}",
                if cfg.bind == "0.0.0.0" {
                    "127.0.0.1"
                } else {
                    &cfg.bind
                },
                cfg.port
            ),
            photos_dir: cfg.photos_dir.display().to_string(),
            settings: vec![],
        }),
        frame: Mutex::new(None),
        frame_cv: Condvar::new(),
        lv_demand: Mutex::new(None),
        last_photo: Mutex::new(None),
        newest_frame_no: AtomicU64::new(0),
        tx: Mutex::new(tx),
        heartbeat: AtomicU64::new(0),
        born: Instant::now(),
    });
    let s = shared.clone();
    std::thread::Builder::new()
        .name("camera".into())
        .spawn(move || {
            Service {
                cfg,
                shared: s,
                cam: None,
                frame_no: 0,
                fps_window: VecDeque::new(),
                read_ms: 0.0,
                lv_logged: None,
                lv_errors: 0,
                lv_retry_at: None,
                lv_empty_since: None,
            }
            .run(rx)
        })
        .expect("spawn camera thread");
    shared
}

struct Service {
    cfg: Config,
    shared: Arc<Shared>,
    cam: Option<Camera>,
    frame_no: u64,
    fps_window: VecDeque<Instant>,
    read_ms: f32,
    /// live view calls that failed in a row (camera in a menu, playback ...): retried slower and
    /// slower, and the camera is reconnected if it keeps failing
    lv_errors: u32,
    lv_retry_at: Option<Instant>,
    /// since when the camera has had no new live view frame ("not ready") in a row
    lv_empty_since: Option<Instant>,
    /// when live view speed was last written to the log
    lv_logged: Option<Instant>,
}

/// Live view failing this many times in a row (with the growing pauses: about half a minute)
/// gets the camera reconnected.
const LV_ERRORS_RECONNECT: u32 = 12;

impl Service {
    fn run(mut self, rx: Receiver<Cmd>) {
        let _ = std::fs::create_dir_all(&self.cfg.photos_dir);
        cleanup_old(&self.cfg.photos_dir, self.cfg.keep_days);
        let mut last_attempt: Option<Instant> = None;
        let mut last_refresh = Instant::now();
        let mut last_frame = Instant::now() - Duration::from_secs(1);
        let mut last_cleanup = Instant::now();

        loop {
            self.shared.beat();
            if self.cam.is_none() {
                if last_attempt.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
                    last_attempt = Some(Instant::now());
                    self.connect();
                    // connected: commands go to the camera now (not answered "not connected")
                    if self.cam.is_some() {
                        continue;
                    }
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(Cmd::Reconnect) => last_attempt = None,
                    Ok(Cmd::Configure(c)) => {
                        self.cfg = *c;
                        self.shared.status.lock().unwrap().photo_size =
                            photo_size_name(&self.cfg.camera);
                        last_attempt = None;
                    }
                    Ok(Cmd::Capture(r)) => {
                        let _ = r
                            .reply
                            .send(Err(CaptureError::new(503, self.not_connected())));
                    }
                    Ok(Cmd::Set(_, _, r)) => {
                        let _ = r.send(Err(self.not_connected()));
                    }
                    Ok(Cmd::Autofocus(r)) => {
                        let _ = r.send(Err(self.not_connected()));
                    }
                    Ok(Cmd::PhotoSize(size, r)) => {
                        self.use_photo_size(size);
                        let _ = r.send(Ok(String::new()));
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                continue;
            }

            let lv_wanted = self
                .shared
                .lv_demand
                .lock()
                .unwrap()
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
            let frame_gap =
                Duration::from_millis(1000 / self.cfg.live_view_fps.clamp(1, 60) as u64);
            // after live view errors: wait before the next try (the idle work goes on meanwhile)
            let lv_paused = self.lv_retry_at.is_some_and(|t| Instant::now() < t);
            let lv_wanted = lv_wanted && !lv_paused;
            let wait = if lv_wanted {
                frame_gap.saturating_sub(last_frame.elapsed())
            } else if lv_paused {
                self.lv_retry_at
                    .map_or(Duration::ZERO, |t| {
                        t.saturating_duration_since(Instant::now())
                    })
                    .min(Duration::from_millis(200))
            } else {
                Duration::from_millis(200)
            };

            let result = match rx.recv_timeout(wait) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let cam = self.cam.as_mut().unwrap();
                    if lv_wanted {
                        let asked = Instant::now();
                        last_frame = asked;
                        let r = cam.live_view_frame();
                        let took = asked.elapsed();
                        match r {
                            Ok(Some(jpeg)) => {
                                let ms = took.as_secs_f32() * 1000.0;
                                self.read_ms = if self.read_ms == 0.0 {
                                    ms
                                } else {
                                    self.read_ms * 0.9 + ms * 0.1
                                };
                                self.lv_ok();
                                self.publish_frame(jpeg);
                                Ok(())
                            }
                            // no new frame yet: ask again very soon (not a whole frame later), so
                            // each frame is picked up as soon as the camera has it; a camera that
                            // stays "not ready" for seconds (warming up, busy) is asked less often
                            Ok(None) => {
                                self.lv_errors = 0;
                                let since = *self.lv_empty_since.get_or_insert(asked);
                                let again = if since.elapsed() > Duration::from_secs(2) {
                                    Duration::from_millis(50)
                                } else {
                                    Duration::from_millis(4)
                                };
                                last_frame = Instant::now() - frame_gap.saturating_sub(again);
                                Ok(())
                            }
                            Err(e) if e.is_fatal() => Err(e),
                            Err(e) => self.lv_failed(e),
                        }
                    } else {
                        let idle_lv = self
                            .shared
                            .lv_demand
                            .lock()
                            .unwrap()
                            .is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                        if cam.is_live_view() && idle_lv {
                            log::info!("nobody is watching live view; turning it off");
                            let _ = cam.stop_live_view();
                            self.lv_logged = None;
                            // (an old frame must not be shown as live when a viewer comes back)
                            *self.shared.frame.lock().unwrap() = None;
                        }
                        cam.tick()
                    }
                }
            };

            if let Err(e) = result {
                self.on_error(e);
                continue;
            }
            if last_refresh.elapsed() > Duration::from_secs(1) {
                last_refresh = Instant::now();
                self.refresh_status();
            }
            if last_cleanup.elapsed() > Duration::from_secs(3600) {
                last_cleanup = Instant::now();
                cleanup_old(&self.cfg.photos_dir, self.cfg.keep_days);
            }
        }
    }

    fn lv_ok(&mut self) {
        self.lv_errors = 0;
        self.lv_retry_at = None;
        self.lv_empty_since = None;
    }

    /// A live view call failed without the camera being lost (in a menu, playback, mode dial
    /// moved, busy): try again later, slower each time (not 30 times a second, with a warning
    /// each), and reconnect if it never works again.
    fn lv_failed(&mut self, e: Error) -> obscura::Result<()> {
        self.lv_errors += 1;
        self.lv_empty_since = None;
        let n = self.lv_errors;
        if n == 1 || n.is_power_of_two() {
            log::warn!("live view: {e} ({n} in a row)");
        }
        self.shared.status.lock().unwrap().last_error = format!("live view: {e}");
        if n >= LV_ERRORS_RECONNECT {
            log::warn!("live view keeps failing; reconnecting the camera");
            self.lv_ok();
            if let Some(cam) = self.cam.take() {
                let _ = cam.close();
            }
            *self.shared.frame.lock().unwrap() = None;
            self.set_state(State::Searching, "Live view keeps failing; reconnecting…");
            return Ok(());
        }
        let pause = Duration::from_millis((100u64 << (n - 1).min(5)).min(3000));
        self.lv_retry_at = Some(Instant::now() + pause);
        Ok(())
    }

    fn not_connected(&self) -> String {
        let s = self.shared.status.lock().unwrap();
        format!("camera not connected: {}", s.message)
    }

    fn connect(&mut self) {
        let opts = self.cfg.camera.clone();
        let serial = Some(self.cfg.usb_serial.as_str()).filter(|s| !s.is_empty());
        let res = match self.cfg.connection {
            Connection::Simulator => Camera::open_sim(opts),
            Connection::Usb => Camera::open_usb(serial, opts),
            Connection::Wifi if self.cfg.wifi_host.trim().is_empty() => Err(Error::NotFound(
                "set the camera's Wi-Fi address first".into(),
            )),
            Connection::Wifi => {
                self.set_state(
                    State::Connecting,
                    &format!(
                        "Connecting to {} over Wi-Fi (accept on the camera if asked)…",
                        self.cfg.wifi_host
                    ),
                );
                Camera::open_wifi(self.cfg.wifi_host.trim(), opts)
            }
            Connection::Auto => match Camera::open_usb(serial, opts.clone()) {
                Err(Error::NotFound(m)) if !self.cfg.wifi_host.trim().is_empty() => {
                    log::debug!("{m}; trying Wi-Fi");
                    Camera::open_wifi(self.cfg.wifi_host.trim(), opts)
                }
                other => other,
            },
        };
        match res {
            Ok(cam) => {
                log::info!("connected: {} via {}", cam.model(), cam.link_description());
                {
                    let mut s = self.shared.status.lock().unwrap();
                    s.state = State::Ready;
                    s.message = "Ready".into();
                    s.model = cam.model().to_owned();
                    s.link = cam.link_description();
                    s.serial = cam.info().serial_number.clone();
                    s.firmware = cam.info().device_version.clone();
                    s.connected_since = Some(now_unix());
                    s.last_error.clear();
                }
                self.cam = Some(cam);
                self.lv_ok();
                self.refresh_status();
            }
            Err(e) => {
                let quiet = matches!(e, Error::NotFound(_));
                if !quiet {
                    log::warn!("connect failed: {e}");
                }
                self.set_state(State::Searching, &e.to_string());
            }
        }
    }

    /// Remember the photo size for this and every later connect ("camera" = never change it).
    fn use_photo_size(&mut self, size: obscura::PhotoSize) {
        if self.cfg.camera.photo_size != size || !self.cfg.camera.best_quality {
            log::info!("photo size: {}", size.as_str());
        }
        self.cfg.camera.photo_size = size;
        self.cfg.camera.best_quality = size != obscura::PhotoSize::Camera;
        self.shared.status.lock().unwrap().photo_size = photo_size_name(&self.cfg.camera);
    }

    fn set_state(&self, st: State, msg: &str) {
        let mut s = self.shared.status.lock().unwrap();
        s.state = st;
        s.message = msg.to_owned();
        if st == State::Searching {
            s.live_view = false;
            s.live_view_fps = 0.0;
            s.connected_since = None;
        }
    }

    fn on_error(&mut self, e: Error) {
        if e.is_fatal() {
            log::error!("camera lost: {e}");
            self.cam = None;
            *self.shared.frame.lock().unwrap() = None;
            self.set_state(
                State::Searching,
                &format!("Camera lost ({e}); reconnecting…"),
            );
            self.shared.status.lock().unwrap().last_error = e.to_string();
        } else {
            log::warn!("{e}");
            self.shared.status.lock().unwrap().last_error = e.to_string();
        }
    }

    fn handle(&mut self, cmd: Cmd) -> obscura::Result<()> {
        match cmd {
            Cmd::Reconnect => {
                if let Some(c) = self.cam.take() {
                    let _ = c.close();
                }
                *self.shared.frame.lock().unwrap() = None;
                self.set_state(State::Searching, "Reconnecting…");
            }
            Cmd::Configure(c) => {
                self.cfg = *c;
                self.shared.status.lock().unwrap().photo_size = photo_size_name(&self.cfg.camera);
                if let Some(cam) = self.cam.take() {
                    let _ = cam.close();
                }
                *self.shared.frame.lock().unwrap() = None;
                let host = if self.cfg.bind == "0.0.0.0" {
                    "127.0.0.1"
                } else {
                    &self.cfg.bind
                };
                self.shared.status.lock().unwrap().api =
                    format!("http://{}:{}", host, self.cfg.port);
                self.set_state(State::Searching, "Applying new settings…");
            }
            Cmd::PhotoSize(size, r) => {
                self.use_photo_size(size);
                let res = self.cam.as_mut().unwrap().set_photo_size(size);
                if let Err(e) = &res {
                    log::warn!("photo size {}: {e}", size.as_str());
                }
                self.refresh_status();
                let fatal = res.as_ref().err().is_some_and(|e| e.is_fatal());
                let quality = self.shared.status.lock().unwrap().quality.clone();
                let _ = r.send(res.map(|_| quality).map_err(|e| e.to_string()));
                if fatal {
                    return Err(Error::Disconnected);
                }
            }
            Cmd::Autofocus(r) => {
                let res = self.cam.as_mut().unwrap().autofocus();
                let _ = r.send(res.as_ref().map(|_| ()).map_err(|e| e.to_string()));
                res?;
            }
            Cmd::Set(k, v, r) => {
                let res = self.cam.as_mut().unwrap().set(&k, &v);
                match &res {
                    Ok(s) => log::info!("{} = {}", s.name, s.value),
                    Err(e) => log::warn!("set {k}={v}: {e}"),
                }
                let fatal = res.as_ref().err().is_some_and(|e| e.is_fatal());
                let _ = r.send(res.map_err(|e| e.to_string()));
                self.refresh_status();
                if fatal {
                    return Err(Error::Disconnected);
                }
            }
            Cmd::Capture(r) => {
                if Instant::now() >= r.deadline {
                    log::warn!("capture dropped: the app stopped waiting for it before the camera was free");
                    let _ = r
                        .reply
                        .send(Err(CaptureError::new(504, "capture request expired")));
                    return Ok(());
                }
                r.started.store(true, Ordering::SeqCst);
                self.set_state(State::Capturing, "Taking a photo…");
                let res = self.cam.as_mut().unwrap().capture();
                let out = match res {
                    Ok(photo) => self.save(photo),
                    Err(e) => Err(e),
                };
                self.set_state(State::Ready, "Ready");
                match out {
                    Ok(c) => {
                        {
                            let mut s = self.shared.status.lock().unwrap();
                            s.captures += 1;
                            s.last_capture = Some(LastCapture {
                                file: c.file_name.clone(),
                                width: c.width,
                                height: c.height,
                                size_kb: c.bytes.len() / 1024,
                                took_ms: c.took_ms,
                                at: now_unix(),
                            });
                        }
                        *self.shared.last_photo.lock().unwrap() = Some(c.clone());
                        let _ = r.reply.send(Ok(c));
                    }
                    Err(e) => {
                        log::error!("capture failed: {e}");
                        {
                            let mut s = self.shared.status.lock().unwrap();
                            s.failed_captures += 1;
                            s.last_error = e.to_string();
                        }
                        let fatal = e.is_fatal();
                        let _ = r.reply.send(Err(CaptureError::from_camera(&e)));
                        if fatal {
                            return Err(e);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn save(&self, photo: obscura::Photo) -> obscura::Result<Captured> {
        let ext = if photo.is_jpeg() { "jpg" } else { "cr3" };
        // only a clean stem goes into the file name (a junk name from the camera made Windows refuse
        // the file: "The filename, directory name, or volume label syntax is incorrect", os error 123)
        let stem = obscura::canon::camera::clean_file_name(&photo.name)
            .and_then(|n| n.rsplit_once('.').map(|(s, _)| s.to_owned()).or(Some(n)))
            .unwrap_or_else(|| "IMG".to_owned());
        let file_name = format!("{}_{}.{ext}", timestamp(), stem);
        let path = self.cfg.photos_dir.join(&file_name);
        // the copy in the photos folder is a convenience: if it can't be written (disk full, bad
        // folder, ...) the photo still goes to the app, and the camera is not dropped
        let write = std::fs::create_dir_all(&self.cfg.photos_dir)
            .and_then(|_| std::fs::write(&path, &photo.data))
            .and_then(|_| match &photo.raw {
                Some(raw) => std::fs::write(path.with_extension("cr3"), raw),
                None => Ok(()),
            });
        if let Err(e) = write {
            log::warn!(
                "could not save {} in {}: {e} (the photo still went to the app)",
                file_name,
                self.cfg.photos_dir.display()
            );
        }
        Ok(Captured {
            file_name,
            path,
            width: photo.width,
            height: photo.height,
            bytes: Arc::new(photo.data),
            took_ms: photo.took.as_millis() as u64,
        })
    }

    fn publish_frame(&mut self, jpeg: Vec<u8>) {
        self.frame_no += 1;
        {
            let mut f = self.shared.frame.lock().unwrap();
            *f = Some((self.frame_no, Arc::new(jpeg)));
            self.shared
                .newest_frame_no
                .store(self.frame_no, Ordering::Relaxed);
        }
        self.shared.frame_cv.notify_all();
        let now = Instant::now();
        self.fps_window.push_back(now);
        while self
            .fps_window
            .front()
            .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(2))
        {
            self.fps_window.pop_front();
        }
        let fps = self.fps_window.len() as f32 / 2.0;
        // live view speed in the log every 10 s while it runs (to compare camera paths)
        if self
            .lv_logged
            .is_none_or(|t| t.elapsed() > Duration::from_secs(10))
        {
            if self.lv_logged.is_some() {
                log::info!(
                    "live view: {fps:.1} fps, {:.1} ms per camera read, {} KB frames ({})",
                    self.read_ms,
                    self.shared
                        .frame
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map_or(0, |f| f.1.len() / 1024),
                    self.cam
                        .as_ref()
                        .map(|c| c.link_description())
                        .unwrap_or_default()
                );
            }
            self.lv_logged = Some(now);
        }
        let mut s = self.shared.status.lock().unwrap();
        s.frames += 1;
        s.live_view_fps = fps;
        s.live_view_read_ms = (self.read_ms * 10.0).round() / 10.0;
    }

    fn refresh_status(&mut self) {
        let Some(cam) = self.cam.as_ref() else { return };
        let settings = cam.settings();
        let mut s = self.shared.status.lock().unwrap();
        s.battery = cam.battery().unwrap_or_default();
        s.shots_left = cam.shots_left();
        s.quality = settings
            .iter()
            .find(|x| x.key == "quality")
            .map(|x| x.value.clone())
            .unwrap_or_default();
        s.live_view = cam.is_live_view();
        if !s.live_view {
            s.live_view_fps = 0.0;
        }
        s.settings = settings;
    }
}

/// The photo size the options ask for, as the status shows it.
pub fn photo_size_name(o: &obscura::Options) -> &'static str {
    if o.best_quality {
        o.photo_size.as_str()
    } else {
        obscura::PhotoSize::Camera.as_str()
    }
}

fn cleanup_old(dir: &std::path::Path, days: u32) {
    if days == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let limit = Duration::from_secs(days as u64 * 86400);
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|a| a > limit);
        if old && e.path().is_file() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Local-ish timestamp "YYYYMMDD-HHMMSS" (UTC; only used for file names).
fn timestamp() -> String {
    let t = now_unix();
    let (days, secs) = (t / 86400, t % 86400);
    // civil-from-days (Howard Hinnant)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_millis())
        .unwrap_or(0);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}{ms:03}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    //! The service against the simulated R100, with the camera pulled out, hanging, busy and
    //! refusing live view. One test: the simulator's trouble switch is global.
    use super::*;
    use obscura::transport::sim::fault::{self, Fault};

    fn wait_for(what: &str, secs: u64, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(
                t.elapsed() < Duration::from_secs(secs),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn camera_trouble() {
        let dir = std::env::temp_dir().join(format!("obscura-test-{}", std::process::id()));
        let cfg = Config {
            connection: Connection::Simulator,
            photos_dir: dir.clone(),
            ..Config::default()
        };
        let sh = start(cfg);
        wait_for("ready", 20, || sh.status().state == State::Ready);

        // live view, and a frame number from an earlier run of the service is not waited on
        let (n, _) = sh.next_frame(None, Duration::from_secs(5)).expect("frame");
        let t = Instant::now();
        let (m, _) = sh
            .next_frame(Some(n + 1_000_000), Duration::from_secs(3))
            .expect("frame for a stale number");
        assert!(m >= n && t.elapsed() < Duration::from_secs(1));

        // two captures at once: both photos, one after the other, while live view runs
        let a = {
            let sh = sh.clone();
            std::thread::spawn(move || sh.capture_blocking(Duration::from_secs(60)))
        };
        let b = sh.capture_blocking(Duration::from_secs(60));
        let a = a.join().unwrap();
        let (a, b) = (a.expect("capture a"), b.expect("capture b"));
        assert_ne!(a.file_name, b.file_name);
        assert!(sh.next_frame(None, Duration::from_secs(5)).is_some());

        // a capture whose asker already gave up is not shot
        let (req, rx) = CaptureReq::new(Instant::now());
        sh.send(Cmd::Capture(req));
        let e = rx
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap_err();
        assert_eq!(e.status, 504, "{e}");

        // busy camera: 409, camera stays connected
        fault::set(Fault::Busy);
        let e = sh.capture_blocking(Duration::from_secs(30)).unwrap_err();
        assert_eq!(e.status, 409, "{e}");
        fault::set(Fault::None);
        assert_eq!(sh.status().state, State::Ready);

        // unplugged in the middle of live view: lost, no stale frame, captures fail at once (503)
        let _ = sh.next_frame(None, Duration::from_secs(5));
        fault::set(Fault::Unplugged);
        wait_for("searching", 10, || sh.status().state == State::Searching);
        assert!(
            sh.latest_frame().is_none(),
            "stale frame kept after the camera was lost"
        );
        let t = Instant::now();
        let e = sh.capture_blocking(Duration::from_secs(30)).unwrap_err();
        assert_eq!(e.status, 503, "{e}");
        assert!(t.elapsed() < Duration::from_secs(3));
        // plugged in again: back by itself, live view too
        fault::set(Fault::None);
        wait_for("ready again", 20, || sh.status().state == State::Ready);
        assert!(sh.next_frame(None, Duration::from_secs(5)).is_some());

        // the camera link hangs in the middle of live view: a capture gives up at its deadline
        // with 504 (and is not shot later); when the link comes back, so does the camera
        let _ = sh.next_frame(None, Duration::from_secs(5));
        fault::set(Fault::Hang);
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        let e = sh.capture_blocking(Duration::from_secs(5)).unwrap_err();
        assert_eq!(e.status, 504, "{e}");
        assert!(t.elapsed() < Duration::from_secs(7));
        assert!(!sh.stuck());
        assert_eq!(sh.status().state, State::Ready);
        assert_eq!(
            silent(sh.status(), Duration::from_secs(26)).state,
            State::Searching
        );
        let shots = sh.status().captures;
        fault::set(Fault::None);
        wait_for("ready after the hang", 20, || {
            sh.status().state == State::Ready
        });
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            sh.status().captures,
            shots,
            "a capture nobody waits for was shot"
        );

        // live view refused (camera in a menu): backs off, says why, and comes back by itself
        fault::set(Fault::LiveViewRefused);
        wait_for("live view error shown", 10, || {
            let _ = sh.next_frame(None, Duration::from_millis(100));
            sh.status().last_error.contains("live view")
        });
        let before = sh.latest_frame().map(|f| f.0).unwrap_or(0);
        fault::set(Fault::None);
        wait_for("live view back", 15, || {
            sh.next_frame(Some(before), Duration::from_millis(500))
                .is_some()
        });
        assert_eq!(sh.status().state, State::Ready);

        // the HTTP API on top: status codes clients act on, and other web pages kept out
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        crate::http::serve(sh.clone(), "127.0.0.1", port).unwrap();
        let ask = |req: &str| -> String {
            use std::io::{Read, Write};
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            c.write_all(req.as_bytes()).unwrap();
            let mut out = Vec::new();
            let _ = c.read_to_end(&mut out);
            String::from_utf8_lossy(&out[..out.len().min(400)]).into_owned()
        };
        let r = ask("POST /api/capture?timeout=15 HTTP/1.1\r\nHost: localhost\r\nOrigin: http://evil.com\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let r = ask("GET /?CMD=Capture HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: no-cors\r\nConnection: close\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let r = ask(
            "GET /api/status HTTP/1.1\r\nHost: attacker.example:5513\r\nConnection: close\r\n\r\n",
        );
        assert!(r.starts_with("HTTP/1.1 403"), "{r}");
        let r = ask("GET /api/liveview.jpg?after=99999999 HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nConnection: close\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        let r = ask("POST /api/capture?timeout=15 HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        assert!(
            r.starts_with("HTTP/1.1 200") && r.contains("X-Photo-Name"),
            "{r}"
        );
        // photo size: S1 by default (an app that says nothing), L Fine for "full", kept on reconnect
        assert_eq!(sh.status().photo_size, "small");
        assert_eq!(sh.status().quality, "S1 Fine JPEG");
        assert!(r.contains("X-Photo-Width: 2976"), "{r}");
        let put = |v: &str| {
            ask(&format!("PUT /api/options HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{v}", v.len()))
        };
        let r = put(r#"{"photo_size":"nonsense"}"#);
        assert!(r.starts_with("HTTP/1.1 400"), "{r}");
        let r = put(r#"{"photo_size":"full"}"#);
        assert!(
            r.starts_with("HTTP/1.1 200") && r.contains("L Fine JPEG"),
            "{r}"
        );
        let r = ask("POST /api/capture?timeout=15 HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        assert!(r.contains("X-Photo-Width: 6000"), "{r}");
        fault::set(Fault::Unplugged);
        wait_for("searching", 10, || sh.status().state == State::Searching);
        let r = ask("POST /api/capture?timeout=15 HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nConnection: close\r\nContent-Length: 0\r\n\r\n");
        assert!(r.starts_with("HTTP/1.1 503"), "{r}");
        fault::set(Fault::None);
        wait_for("ready again", 20, || sh.status().state == State::Ready);
        assert_eq!(sh.status().quality, "L Fine JPEG");
        let r = put(r#"{"photo_size":"auto"}"#);
        // (answered at once with the quality, or remembered for the connect still under way)
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        wait_for("S1 after the switch", 10, || {
            sh.status().state == State::Ready && sh.status().quality == "S1 Fine JPEG"
        });
        let r = ask("GET /api/options HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        assert!(r.contains(r#""photo_size":"small""#), "{r}");

        let _ = std::fs::remove_dir_all(dir);
    }
}
