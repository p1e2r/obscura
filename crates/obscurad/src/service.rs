//! The camera service: one thread owns the camera, keeps it connected,
//! streams live view on demand and runs captures and setting changes.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use obscura::{Camera, Error, Setting};
use serde::Serialize;

use crate::config::{Config, Connection};

pub enum Cmd {
    /// Take a photo. The Instant is when the asker stops waiting: a capture still in the queue by
    /// then is dropped, not shot (no late surprise photo nobody gets).
    Capture(Sender<Result<Captured, String>>, Instant),
    Set(String, String, Sender<Result<Setting, String>>),
    Autofocus(Sender<Result<(), String>>),
    Reconnect,
    Configure(Box<Config>),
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
    pub live_view: bool,
    pub live_view_fps: f32,
    /// How long the camera link takes to hand over one live view frame (ms, average of the last
    /// frames): high on Windows' own driver, low on WinUSB.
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
    tx: Mutex<Sender<Cmd>>,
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
        let (g, _) = self
            .frame_cv
            .wait_timeout_while(g, timeout, |f| match (f, after) {
                (None, _) => true,
                (Some((n, _)), Some(a)) => *n <= a,
                (Some(_), None) => false,
            })
            .unwrap();
        g.clone().filter(|(n, _)| after.map_or(true, |a| *n > a))
    }

    pub fn capture_blocking(&self, timeout: Duration) -> Result<Captured, String> {
        let (tx, rx) = channel();
        self.send(Cmd::Capture(tx, Instant::now() + timeout));
        rx.recv_timeout(timeout)
            .map_err(|_| "capture timed out".to_string())?
    }

    pub fn set_blocking(&self, key: &str, value: &str) -> Result<Setting, String> {
        let (tx, rx) = channel();
        self.send(Cmd::Set(key.into(), value.into(), tx));
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "camera did not answer".to_string())?
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }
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
        tx: Mutex::new(tx),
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
                driver: crate::driver::Driver::default(),
                read_ms: 0.0,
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
    driver: crate::driver::Driver,
    read_ms: f32,
}

impl Service {
    fn run(mut self, rx: Receiver<Cmd>) {
        let _ = std::fs::create_dir_all(&self.cfg.photos_dir);
        cleanup_old(&self.cfg.photos_dir, self.cfg.keep_days);
        let mut last_attempt: Option<Instant> = None;
        let mut last_refresh = Instant::now();
        let mut last_frame = Instant::now() - Duration::from_secs(1);
        let mut last_cleanup = Instant::now();

        loop {
            if self.cam.is_none() {
                if last_attempt.map_or(true, |t| t.elapsed() > Duration::from_secs(2)) {
                    last_attempt = Some(Instant::now());
                    self.connect();
                }
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(Cmd::Reconnect) => last_attempt = None,
                    Ok(Cmd::Configure(c)) => {
                        self.cfg = *c;
                        last_attempt = None;
                    }
                    Ok(Cmd::Capture(r, _)) => {
                        let _ = r.send(Err(self.not_connected()));
                    }
                    Ok(Cmd::Set(_, _, r)) => {
                        let _ = r.send(Err(self.not_connected()));
                    }
                    Ok(Cmd::Autofocus(r)) => {
                        let _ = r.send(Err(self.not_connected()));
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
                .map_or(false, |t| t.elapsed() < Duration::from_secs(3));
            let frame_gap =
                Duration::from_millis(1000 / self.cfg.live_view_fps.clamp(1, 60) as u64);
            let wait = if lv_wanted {
                frame_gap.saturating_sub(last_frame.elapsed())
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
                                self.publish_frame(jpeg);
                                Ok(())
                            }
                            // no new frame yet: ask again very soon (not a whole frame later), so
                            // each frame is picked up as soon as the camera has it
                            Ok(None) => {
                                last_frame = Instant::now() - frame_gap + Duration::from_millis(4);
                                Ok(())
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        let idle_lv = self
                            .shared
                            .lv_demand
                            .lock()
                            .unwrap()
                            .map_or(true, |t| t.elapsed() > Duration::from_secs(15));
                        if cam.is_live_view() && idle_lv {
                            log::info!("nobody is watching live view; turning it off");
                            let _ = cam.stop_live_view();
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
                let link = cam.link_description();
                self.cam = Some(cam);
                self.refresh_status();
                if self.cfg.connection != Connection::Simulator {
                    self.driver
                        .connected(&link, self.cfg.usb_driver != "windows");
                }
            }
            Err(e) => {
                let quiet = matches!(e, Error::NotFound(_));
                if !quiet {
                    log::warn!("connect failed: {e}");
                    if matches!(self.cfg.connection, Connection::Usb | Connection::Auto) {
                        self.driver.open_failed(&e.to_string());
                    }
                }
                self.set_state(State::Searching, &e.to_string());
            }
        }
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
                self.set_state(State::Searching, "Reconnecting…");
            }
            Cmd::Configure(c) => {
                self.cfg = *c;
                if let Some(cam) = self.cam.take() {
                    let _ = cam.close();
                }
                self.shared.status.lock().unwrap().api =
                    format!("http://{}:{}", self.cfg.bind, self.cfg.port);
                self.set_state(State::Searching, "Applying new settings…");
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
                let fatal = res.as_ref().err().map_or(false, |e| e.is_fatal());
                let _ = r.send(res.map_err(|e| e.to_string()));
                self.refresh_status();
                if fatal {
                    return Err(Error::Disconnected);
                }
            }
            Cmd::Capture(r, deadline) => {
                if Instant::now() >= deadline {
                    log::warn!("capture dropped: the app stopped waiting for it before the camera was free");
                    let _ = r.send(Err("capture request expired".into()));
                    return Ok(());
                }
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
                        let _ = r.send(Ok(c));
                    }
                    Err(e) => {
                        log::error!("capture failed: {e}");
                        {
                            let mut s = self.shared.status.lock().unwrap();
                            s.failed_captures += 1;
                            s.last_error = e.to_string();
                        }
                        let fatal = e.is_fatal();
                        let _ = r.send(Err(e.to_string()));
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
        *self.shared.frame.lock().unwrap() = Some((self.frame_no, Arc::new(jpeg)));
        self.shared.frame_cv.notify_all();
        let now = Instant::now();
        self.fps_window.push_back(now);
        while self
            .fps_window
            .front()
            .map_or(false, |t| now.duration_since(*t) > Duration::from_secs(2))
        {
            self.fps_window.pop_front();
        }
        let mut s = self.shared.status.lock().unwrap();
        s.frames += 1;
        s.live_view_fps = self.fps_window.len() as f32 / 2.0;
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
            .map_or(false, |a| a > limit);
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
