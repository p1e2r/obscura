//! HTTP API.
//!
//! Two dialects on one port:
//! * digiCamControl's web server API (`/?CMD=Capture`, `/?slc=get&param1=…`,
//!   `/liveview.jpg`, `/image/<name>`), so apps written for digiCamControl
//!   work without changes.
//! * A native JSON API under `/api/`.

use std::io::{Cursor, Read};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::service::Shared;

type Resp = Response<Box<dyn Read + Send>>;

pub fn serve(shared: Arc<Shared>, bind: &str, port: u16) -> std::io::Result<()> {
    let addr = format!("{bind}:{port}");
    let server = Server::http(&addr)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("{addr}: {e}")))?;
    log::info!("HTTP API on http://{addr}");
    std::thread::Builder::new()
        .name("http".into())
        .spawn(move || {
            for req in server.incoming_requests() {
                let shared = shared.clone();
                std::thread::spawn(move || handle(req, shared));
            }
        })?;
    Ok(())
}

fn handle(req: Request, shared_arc: Arc<Shared>) {
    let shared: &Shared = &shared_arc;
    let url = req.url().to_owned();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let q = parse_query(query);
    let get = |k: &str| {
        q.iter()
            .find(|(a, _)| a.eq_ignore_ascii_case(k))
            .map(|(_, b)| b.as_str())
            .unwrap_or("")
    };
    let path = path.trim_end_matches('/').to_owned();
    let method = req.method().clone();

    // Only this PC's own pages may use the camera: a web page opened in a browser on this PC must not
    // be able to take pictures or read photos. Browsers send Origin on cross-site requests; allowed
    // are localhost pages and the origins in the config's `allowed_origins`. A Host that is a name other than localhost is a DNS-rebinding
    // trick (an IP address is fine, for Obscura on the LAN).
    let header = |k: &'static str| -> Option<String> {
        req.headers()
            .iter()
            .find(|h| h.field.equiv(k))
            .map(|h| h.value.as_str().to_ascii_lowercase())
    };
    if let Some(origin) = header("Origin") {
        if !origin_ok(&origin) {
            let _ = req.respond(err(403, "not allowed from this page"));
            return;
        }
    }
    // A web page can also reach the camera without fetch: an <img> or a link (no Origin header).
    // Browsers mark those (Sec-Fetch-Mode no-cors / navigate, Sec-Fetch-Site cross-site): they may only
    // see the live view and this status page, never take a photo, change a setting or read photos.
    // Apps use fetch (cors, their own Origin above); programs (no Sec-Fetch headers) are fine.
    let site = header("Sec-Fetch-Site").unwrap_or_default();
    let mode = header("Sec-Fetch-Mode").unwrap_or_default();
    if !site.is_empty() && site != "same-origin" && site != "none" && mode != "cors" {
        let p = req
            .url()
            .split('?')
            .next()
            .unwrap_or("")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        let has_cmd = q
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("CMD") || k.eq_ignore_ascii_case("slc"));
        let harmless = matches!(
            p.as_str(),
            "" | "/api/liveview.jpg"
                | "/liveview.jpg"
                | "/api/liveview.mjpg"
                | "/liveview.mjpg"
                | "/api/status"
        ) && !has_cmd;
        if !harmless {
            let _ = req.respond(err(403, "not allowed from this page"));
            return;
        }
    }
    if let Some(host) = header("Host") {
        if !host_ok(&host) {
            let _ = req.respond(err(403, "not allowed"));
            return;
        }
    }

    if method == Method::Options {
        let _ = req.respond(with_cors(Response::empty(204).boxed()));
        return;
    }
    // MJPEG streams take over the request
    if path == "/api/liveview.mjpg" || path == "/liveview.mjpg" {
        stream_mjpeg(req, shared_arc.clone());
        return;
    }

    let mut req = req;
    let body = {
        let mut s = String::new();
        let _ = req.as_reader().take(1 << 20).read_to_string(&mut s);
        s
    };

    let resp: Resp = match (method, path.as_str()) {
        // ---------- digiCamControl compatible ----------
        (Method::Get, "") if !get("CMD").is_empty() => dcc_cmd(shared, get("CMD")),
        (Method::Get, "") if !get("slc").is_empty() => {
            dcc_slc(shared, get("slc"), get("param1"), get("param2"))
        }
        (Method::Get, "") => html(STATUS_PAGE),
        (Method::Get, "/liveview.jpg") | (Method::Get, "/api/liveview.jpg") => {
            liveview_jpg(shared, get("after").parse().ok())
        }
        (Method::Get, p) if p.starts_with("/image/") => image(shared, &p["/image/".len()..]),

        // ---------- native ----------
        (Method::Get, "/api/status") => json_resp(200, &shared.status()),
        (Method::Get, "/api/settings") => json_resp(200, &shared.status().settings),
        (Method::Get, p) if p.starts_with("/api/settings/") => {
            let key = decode(&p["/api/settings/".len()..]);
            match shared
                .status()
                .settings
                .into_iter()
                .find(|s| s.key == key || format!("0x{:04x}", s.code) == key)
            {
                Some(s) => json_resp(200, &s),
                None => err(404, &format!("unknown setting {key}")),
            }
        }
        (Method::Put | Method::Post, p) if p.starts_with("/api/settings/") => {
            let key = decode(&p["/api/settings/".len()..]);
            let value = value_from(&body).unwrap_or_else(|| get("value").to_owned());
            match shared.set_blocking(&key, &value) {
                Ok(s) => json_resp(200, &s),
                Err(e) => err(cam_status(&e, 400), &e),
            }
        }
        (Method::Put | Method::Post, "/api/settings") => {
            // {"iso":"400","shutter":"1/125"}: applied in order, results per key
            let map: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&body).unwrap_or_default();
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let v = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                out.insert(
                    k.clone(),
                    match shared.set_blocking(&k, &v) {
                        Ok(s) => json!({"ok": true, "value": s.value}),
                        Err(e) => json!({"ok": false, "error": e}),
                    },
                );
            }
            json_resp(200, &out)
        }
        // ?timeout=<seconds>: how long the app waits (default 30 s). A capture still
        // waiting for the camera after that is dropped instead of shot later.
        (Method::Post, "/api/capture") => match shared.capture_blocking(Duration::from_secs(
            get("timeout").parse::<u64>().unwrap_or(30).clamp(5, 120),
        )) {
            Ok(c) => {
                if get("format") == "json" {
                    json_resp(
                        200,
                        &json!({"ok": true, "file": c.file_name, "path": c.path, "width": c.width, "height": c.height,
                        "bytes": c.bytes.len(), "took_ms": c.took_ms, "url": format!("/image/{}", c.file_name)}),
                    )
                } else {
                    let r = Response::new(
                        StatusCode(200),
                        vec![],
                        Cursor::new(c.bytes.to_vec()),
                        Some(c.bytes.len()),
                        None,
                    )
                    .boxed();
                    with_cors(r)
                        .with_header(hdr("Content-Type", "image/jpeg"))
                        .with_header(hdr("X-Photo-Name", &c.file_name))
                        .with_header(hdr("X-Photo-Width", &c.width.to_string()))
                        .with_header(hdr("X-Photo-Height", &c.height.to_string()))
                        .with_header(hdr(
                            "Access-Control-Expose-Headers",
                            "X-Photo-Name, X-Photo-Width, X-Photo-Height",
                        ))
                }
            }
            Err(e) => err(e.status, &e.message),
        },
        (Method::Get, "/api/last") => match shared.last_photo.lock().unwrap().clone() {
            Some(c) => jpeg(c.bytes.to_vec()),
            None => err(404, "no photo yet"),
        },
        (Method::Post, "/api/autofocus") => {
            let (tx, rx) = std::sync::mpsc::channel();
            shared.send(crate::service::Cmd::Autofocus(tx));
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Ok(())) => json_resp(200, &json!({"ok": true})),
                Ok(Err(e)) => err(cam_status(&e, 502), &e),
                Err(_) => err(504, "camera did not answer"),
            }
        }
        // {"photo_size": "auto" | "full" | "small" | "large" | "camera" | <long side in px>}: which
        // JPEG the camera makes, now and on every connect (also --photo-size at start)
        (Method::Get, "/api/options") => {
            json_resp(200, &json!({"photo_size": shared.status().photo_size}))
        }
        (Method::Put | Method::Post, "/api/options") => {
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let want = match v.get("photo_size") {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Number(n)) => n.to_string(),
                _ => get("photo_size").to_owned(),
            };
            match obscura::PhotoSize::parse(&want) {
                None => err(400, &format!("unknown photo size {want:?}")),
                Some(size) => match shared.set_photo_size_blocking(size) {
                    Ok(quality) => json_resp(
                        200,
                        &json!({"ok": true, "photo_size": size.as_str(), "quality": quality}),
                    ),
                    Err(e) => err(cam_status(&e, 502), &e),
                },
            }
        }
        (Method::Post, "/api/reconnect") => {
            shared.send(crate::service::Cmd::Reconnect);
            json_resp(200, &json!({"ok": true}))
        }
        _ => err(404, "not found"),
    };
    let _ = req.respond(resp);
}

// ---------- digiCamControl dialect ----------

fn dcc_cmd(shared: &Shared, cmd: &str) -> Resp {
    match cmd.to_ascii_lowercase().as_str() {
        "capture" | "capturenoaf" | "captureall" => {
            // digiCamControl returns at once; clients poll "lastcaptured".
            // digiCamControl clients poll "lastcaptured" for a few seconds; after 20 s nobody waits
            let wait = Duration::from_secs(20);
            let (req, rx) = crate::service::CaptureReq::new(std::time::Instant::now() + wait);
            shared.send(crate::service::Cmd::Capture(req));
            std::thread::spawn(move || {
                if let Ok(Err(e)) = rx.recv_timeout(wait + Duration::from_secs(40)) {
                    log::warn!("capture (digiCamControl API): {e}");
                }
            });
            text("OK")
        }
        "liveviewwnd_show" | "liveview_show" | "startliveview" => {
            shared.want_live_view();
            text("OK")
        }
        "liveviewwnd_hide" | "liveview_hide" | "stopliveview" => text("OK"),
        "autofocus" | "liveview_focus" => {
            let (tx, _rx) = std::sync::mpsc::channel();
            shared.send(crate::service::Cmd::Autofocus(tx));
            text("OK")
        }
        _ => text("OK"),
    }
}

fn dcc_slc(shared: &Shared, slc: &str, p1: &str, p2: &str) -> Resp {
    let name = p1.trim();
    match slc.to_ascii_lowercase().as_str() {
        "get" => {
            if name.eq_ignore_ascii_case("lastcaptured") {
                return text(
                    &shared
                        .last_photo
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|c| c.file_name.clone())
                        .unwrap_or_else(|| "-".into()),
                );
            }
            if name.eq_ignore_ascii_case("session.folder") {
                return text(&shared.status().photos_dir);
            }
            if name.eq_ignore_ascii_case("camera.devicename") || name.eq_ignore_ascii_case("camera")
            {
                return text(&shared.status().model);
            }
            match find_setting(shared, name) {
                Some(s) => text(&s.value),
                None => text("Unknown parameter"),
            }
        }
        "list" => {
            if name.eq_ignore_ascii_case("cameras") {
                return json_resp(200, &vec![shared.status().model]);
            }
            match find_setting(shared, name) {
                Some(s) => json_resp(200, &s.options),
                None => text("Unknown parameter"),
            }
        }
        "set" => match shared.set_blocking(name, p2) {
            Ok(_) => text("OK"),
            Err(e) => text(&format!("error: {e}")),
        },
        "capture" => dcc_cmd(shared, "capture"),
        _ => text("Unknown parameter"),
    }
}

fn find_setting(shared: &Shared, name: &str) -> Option<obscura::Setting> {
    let key = obscura::canon::props::by_key(name)
        .map(|d| d.key.to_owned())
        .unwrap_or_else(|| name.to_lowercase());
    shared.status().settings.into_iter().find(|s| s.key == key)
}

// ---------- live view ----------

/// One live view frame. `?after=<n>` waits (up to 1.5 s) for a frame newer than frame number n, so a
/// client can ask again straight after each frame and get every new one as soon as it exists, with no
/// fixed delay (lower latency than polling). The frame number comes back in `X-Frame`.
fn liveview_jpg(shared: &Shared, after: Option<u64>) -> Resp {
    shared.want_live_view();
    // freshest frame if recent; otherwise wait for one
    let f = shared.next_frame(after, Duration::from_millis(1500));
    match f {
        Some((n, data)) => jpeg(data.to_vec())
            .with_header(hdr("Cache-Control", "no-store"))
            .with_header(hdr("X-Frame", &n.to_string()))
            .with_header(hdr("Access-Control-Expose-Headers", "X-Frame")),
        None => err(503, "no live view yet"),
    }
}

struct Mjpeg {
    shared: Arc<Shared>,
    last: Option<u64>,
    last_jpeg: Option<Arc<Vec<u8>>>,
    /// 5 s waits in a row without a new frame
    misses: u32,
    buf: Vec<u8>,
    pos: usize,
}

/// A stream that has never had a frame ends after this many 5 s waits.
const MJPEG_MAX_MISSES: u32 = 12;

impl Read for Mjpeg {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.pos >= self.buf.len() {
            let f = match self.shared.next_frame(self.last, Duration::from_secs(5)) {
                Some((n, f)) => {
                    self.last = Some(n);
                    self.misses = 0;
                    self.last_jpeg = Some(f.clone());
                    f
                }
                None => {
                    // camera away: send the last picture again now and then, so a viewer that
                    // went away is noticed (the write fails) instead of this thread waiting for
                    // it, and asking for live view, for good
                    self.misses += 1;
                    match &self.last_jpeg {
                        Some(f) => f.clone(),
                        None if self.misses >= MJPEG_MAX_MISSES => return Ok(0),
                        None => continue,
                    }
                }
            };
            self.buf.clear();
            self.buf.extend_from_slice(
                format!(
                    "--obscuraframe\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    f.len()
                )
                .as_bytes(),
            );
            self.buf.extend_from_slice(&f);
            self.buf.extend_from_slice(b"\r\n");
            self.pos = 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn stream_mjpeg(req: Request, shared: Arc<Shared>) {
    shared.want_live_view();
    let body = Mjpeg {
        shared,
        last: None,
        last_jpeg: None,
        misses: 0,
        buf: Vec::new(),
        pos: 0,
    };
    let r = Response::new(
        StatusCode(200),
        vec![],
        Box::new(body) as Box<dyn Read + Send>,
        None,
        None,
    );
    let r = with_cors(r)
        .with_header(hdr(
            "Content-Type",
            "multipart/x-mixed-replace; boundary=obscuraframe",
        ))
        .with_header(hdr("Cache-Control", "no-store"));
    let _ = req.respond(r);
}

// ---------- helpers ----------

/// HTTP status for a camera error text: 503 no camera, 504 no answer, otherwise `other` (400 a
/// value the camera won't take, 502 the camera refused).
fn cam_status(e: &str, other: u16) -> u16 {
    if e.starts_with("camera not connected")
        || e.contains("disconnected")
        || e.starts_with("USB error")
    {
        503
    } else if e.starts_with("camera did not answer") || e.contains("did not answer in time") {
        504
    } else {
        other
    }
}

/// Page origins besides localhost allowed to use the API (the config's `allowed_origins`).
static ALLOWED_ORIGINS: std::sync::RwLock<Option<Vec<String>>> = std::sync::RwLock::new(None);

/// Set the extra allowed origins (lower case compared, exact match).
pub fn set_allowed_origins(list: &[String]) {
    *ALLOWED_ORIGINS.write().unwrap_or_else(|e| e.into_inner()) =
        Some(list.iter().map(|o| o.trim().to_ascii_lowercase()).collect());
}

fn origin_ok(origin: &str) -> bool {
    let list = ALLOWED_ORIGINS.read().unwrap_or_else(|e| e.into_inner());
    match &*list {
        Some(l) => origin_ok_with(origin, l),
        None => origin_ok_with(origin, &crate::config::default_allowed_origins()),
    }
}

fn origin_ok_with(origin: &str, allowed: &[String]) -> bool {
    if allowed.iter().any(|o| o == origin) {
        return true;
    }
    let rest = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .unwrap_or("");
    let host = rest.rsplit_once(':').map_or(rest, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            rest
        }
    });
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn host_ok(host: &str) -> bool {
    let h = if host.starts_with('[') {
        host.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host.rsplit_once(':').map_or(host, |(h, _)| h)
    };
    h == "localhost" || h.parse::<std::net::IpAddr>().is_ok()
}

fn image(shared: &Shared, name: &str) -> Resp {
    let name = decode(name);
    if !plain_photo_name(&name) {
        return err(400, "bad name");
    }
    if let Some(c) = shared.last_photo.lock().unwrap().as_ref() {
        if c.file_name == name {
            return jpeg(c.bytes.to_vec());
        }
    }
    let dir = shared.status().photos_dir;
    match std::fs::read(std::path::Path::new(&dir).join(&name)) {
        Ok(b) => jpeg(b),
        Err(_) => err(404, "no such photo"),
    }
}

fn plain_photo_name(name: &str) -> bool {
    // a plain file name only (no folders, drive letters, Windows stream or device names like CON.jpg)
    // (Windows ignores spaces at the end of a name part: "CON .jpg" is the console too)
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    !(device
        || name.is_empty()
        || name.len() > 200
        || name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ')))
}

fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (decode(k), decode(v))
        })
        .collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
                {
                    Ok(v) => {
                        out.push(v);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn value_from(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    match v.get("value")? {
        serde_json::Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn hdr(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

fn with_cors(r: Resp) -> Resp {
    r.with_header(hdr("Access-Control-Allow-Origin", "*"))
        .with_header(hdr(
            "Access-Control-Allow-Methods",
            "GET, POST, PUT, OPTIONS",
        ))
        .with_header(hdr("Access-Control-Allow-Headers", "Content-Type"))
}

fn text(s: &str) -> Resp {
    with_cors(Response::from_string(s).boxed())
        .with_header(hdr("Content-Type", "text/plain; charset=utf-8"))
}

fn html(s: &str) -> Resp {
    with_cors(Response::from_string(s).boxed())
        .with_header(hdr("Content-Type", "text/html; charset=utf-8"))
}

fn jpeg(b: Vec<u8>) -> Resp {
    let n = b.len();
    with_cors(Response::new(
        StatusCode(200),
        vec![],
        Box::new(Cursor::new(b)) as Box<dyn Read + Send>,
        Some(n),
        None,
    ))
    .with_header(hdr("Content-Type", "image/jpeg"))
}

fn json_resp<T: serde::Serialize>(code: u16, v: &T) -> Resp {
    with_cors(
        Response::from_string(serde_json::to_string(v).unwrap_or_default())
            .with_status_code(code)
            .boxed(),
    )
    .with_header(hdr("Content-Type", "application/json"))
}

fn err(code: u16, msg: &str) -> Resp {
    json_resp(code, &json!({"ok": false, "error": msg}))
}

const STATUS_PAGE: &str = include_str!("status.html");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let allowed = vec!["app://client".to_owned()];
        for ok in [
            "app://client",
            "http://localhost:3000",
            "http://127.0.0.1",
            "https://[::1]:8443",
        ] {
            assert!(origin_ok_with(ok, &allowed), "{ok}");
        }
        for bad in [
            "null",
            "http://evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.nip.io",
            "file://",
            "app://clientx",
        ] {
            assert!(!origin_ok_with(bad, &allowed), "{bad}");
        }
    }

    #[test]
    fn hosts() {
        for ok in [
            "localhost:5513",
            "127.0.0.1:5513",
            "192.168.1.20:5513",
            "[::1]:5513",
            "localhost",
        ] {
            assert!(host_ok(ok), "{ok}");
        }
        for bad in [
            "evil.com:5513",
            "localhost.evil.com",
            "127.0.0.1.nip.io:5513",
        ] {
            assert!(!host_ok(bad), "{bad}");
        }
    }

    #[test]
    fn photo_names() {
        for ok in ["20261206-101010123_IMG_0001.jpg", "a b.jpg", "x.cr3"] {
            assert!(plain_photo_name(ok), "{ok}");
        }
        for bad in [
            "",
            "../x.jpg",
            "..\\x.jpg",
            "C:x.jpg",
            "a/b.jpg",
            ".hidden",
            "CON.jpg",
            "con .jpg",
            "COM1.jpg",
            "lpt9",
            "x.jpg:stream",
            "x%00.jpg",
        ] {
            assert!(!plain_photo_name(bad), "{bad}");
        }
    }

    #[test]
    fn statuses() {
        assert_eq!(
            cam_status("camera not connected: Looking for the camera…", 400),
            503
        );
        assert_eq!(cam_status("camera did not answer", 400), 504);
        assert_eq!(
            cam_status("'x' is not a valid value for iso; valid: 100", 400),
            400
        );
    }
}
