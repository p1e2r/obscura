//! obscurad — runs the camera, serves the HTTP API and shows a status window.
//!
//!   obscurad                 window + API (default)
//!   obscurad --headless      API only (run as a background service)
//!   obscurad --sim           use the simulated camera (--sim-model r50 for an R50)
//!   obscurad --wifi 1.2.3.4  connect over Wi-Fi
//!   obscurad --port 5513     HTTP port (5513 = digiCamControl's)
//!   obscurad --list          list cameras on USB and exit
//!   obscurad --shoot out.jpg take one photo and exit

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod config;
mod gui;
mod http;
mod logger;
mod service;

use std::path::PathBuf;
use std::time::Duration;

use config::{Config, Connection};

/// How long a headless start waits for its port.
const PORT_WAIT: Duration = Duration::from_secs(10);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let val = |f: &str| {
        args.iter()
            .position(|a| a == f)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };

    if has("--help") || has("-h") {
        println!("{}", HELP);
        return;
    }
    #[cfg(windows)]
    if has("--headless") || has("--list") || has("--shoot") {
        attach_console();
    }
    logger::init(has("--verbose") || has("-v"));

    if has("--list") {
        #[cfg(windows)]
        match obscura::transport::wpd::list() {
            Ok(l) => l.iter().for_each(|c| {
                println!("{} ({}) via Windows camera driver", c.name, c.manufacturer)
            }),
            Err(e) => eprintln!("{e}"),
        }
        #[cfg(not(windows))]
        match obscura::list_usb() {
            Ok(l) if l.is_empty() => println!("No Canon camera found on USB."),
            Ok(l) => l.iter().for_each(|c| {
                println!(
                    "{} (USB {:04x}:{:04x}) serial {} at {}",
                    c.product, c.vendor_id, c.product_id, c.serial, c.location
                )
            }),
            Err(e) => eprintln!("{e}"),
        }
        return;
    }

    let cfg_path = val("--config")
        .map(PathBuf::from)
        .unwrap_or_else(Config::path);
    let mut cfg = Config::load(&cfg_path);
    if has("--sim") {
        cfg.connection = Connection::Simulator;
    }
    if let Some(m) = val("--sim-model").or_else(|| std::env::var("OBSCURA_SIM_MODEL").ok()) {
        match obscura::transport::sim::SimModel::parse(&m) {
            Some(m) => obscura::transport::sim::set_default_model(m),
            None => eprintln!("unknown simulated model {m:?} (r100, r50, r50-hdr)"),
        }
    }
    if let Some(h) = val("--wifi") {
        cfg.connection = Connection::Wifi;
        cfg.wifi_host = h;
    }
    if has("--usb") {
        cfg.connection = Connection::Usb;
    }
    if let Some(p) = val("--port").and_then(|p| p.parse().ok()) {
        cfg.port = p;
    }
    if let Some(b) = val("--bind") {
        cfg.bind = b;
    }
    if let Some(d) = val("--photos") {
        cfg.photos_dir = PathBuf::from(d);
    }
    if let Some(v) = val("--photo-size") {
        match obscura::PhotoSize::parse(&v) {
            Some(size) => {
                cfg.camera.photo_size = size;
                cfg.camera.best_quality = size != obscura::PhotoSize::Camera;
            }
            None => log::warn!("--photo-size {v}: unknown (small, large, camera); ignored"),
        }
    }

    if let Some(out) = val("--shoot") {
        std::process::exit(shoot_once(&cfg, &out));
    }

    log::info!(
        "obscura {} starting (config {})",
        env!("CARGO_PKG_VERSION"),
        cfg_path.display()
    );
    let shared = service::start(cfg.clone());
    service::watchdog(shared.clone(), has("--headless"));
    http::set_allowed_origins(&cfg.allowed_origins);
    // headless: the port may still be held by the copy that is just closing (an app that restarted).
    // Without its API this program is of no use to anyone, and keeps the camera from the next one: it
    // ends, so whoever runs it starts it again. (It ran on for good, and the app waited for it.)
    let headless = has("--headless");
    let mut served = http::serve(shared.clone(), &cfg.bind, cfg.port);
    let start = std::time::Instant::now();
    while headless && served.is_err() && start.elapsed() < PORT_WAIT {
        std::thread::sleep(Duration::from_millis(500));
        served = http::serve(shared.clone(), &cfg.bind, cfg.port);
    }
    if let (true, Err(e)) = (headless, &served) {
        log::error!("cannot start the HTTP API: {e}; ending (is digiCamControl or another copy of Obscura running?)");
        std::process::exit(4);
    }
    if let Err(e) = served {
        log::error!(
            "cannot start the HTTP API: {e}. Is digiCamControl or another copy of Obscura running?"
        );
        shared.status.lock().unwrap().last_error = format!("HTTP API not running: {e}");
    }

    if headless {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
    if let Err(e) = gui::run(shared, cfg, cfg_path) {
        log::error!("window failed: {e}; continuing headless");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
}

fn shoot_once(cfg: &Config, out: &str) -> i32 {
    let opts = cfg.camera.clone();
    let cam = match cfg.connection {
        Connection::Simulator => obscura::Camera::open_sim(opts),
        Connection::Wifi => obscura::Camera::open_wifi(&cfg.wifi_host, opts),
        _ => obscura::Camera::open_usb(None, opts),
    };
    let mut cam = match cam {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match cam.capture() {
        Ok(p) => {
            if let Err(e) = std::fs::write(out, &p.data) {
                eprintln!("{out}: {e}");
                return 1;
            }
            println!(
                "{out}: {}x{} ({} KB) in {:?}",
                p.width,
                p.height,
                p.data.len() / 1024,
                p.took
            );
            let _ = cam.close();
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(windows)]
fn attach_console() {
    extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    unsafe {
        AttachConsole(u32::MAX);
    }
}

const HELP: &str = "obscurad - open-source Canon EOS camera service

USAGE: obscurad [options]

  --headless        no window, API only
  --sim             use the simulated camera
  --sim-model <m>   which body it simulates: r100 (default), r50, r50-hdr (R50 with HDR PQ on)
  --usb             USB only
  --wifi <ip>       connect over Wi-Fi (camera in 'Connect to EOS Utility' mode)
  --port <n>        HTTP port (default 5513, digiCamControl compatible)
  --bind <addr>     HTTP address (default 127.0.0.1; 0.0.0.0 for the network)
  --photos <dir>    where photos are saved
  --config <file>   config file
  --photo-size <s>  JPEG the camera makes: small (S1, ~3000 px; default), large (L Fine),
                    camera (leave the camera's setting); auto/full and pixel sizes work too
  --list            list cameras on USB
  --shoot <file>    take one photo, save it, exit
  -v, --verbose     debug logging";
