//! Logger that prints to stderr and keeps the last lines for the window.

use std::collections::VecDeque;
use std::sync::Mutex;

static LINES: Mutex<VecDeque<(log::Level, String)>> = Mutex::new(VecDeque::new());
const KEEP: usize = 300;

struct Logger {
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level
            && (m.target().starts_with("obscura") || m.level() <= log::Level::Warn)
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let t = crate::service::now_unix() % 86400;
        let line = format!(
            "{:02}:{:02}:{:02} {:<5} {}",
            t / 3600,
            t / 60 % 60,
            t % 60,
            r.level(),
            r.args()
        );
        eprintln!("{line}");
        if r.level() <= log::Level::Info {
            let mut l = LINES.lock().unwrap();
            l.push_back((r.level(), line));
            while l.len() > KEEP {
                l.pop_front();
            }
        }
    }
    fn flush(&self) {}
}

pub fn init(verbose: bool) {
    let level = match std::env::var("RUST_LOG").ok().as_deref() {
        Some("trace") => log::LevelFilter::Trace,
        Some("debug") => log::LevelFilter::Debug,
        _ if verbose => log::LevelFilter::Debug,
        _ => log::LevelFilter::Info,
    };
    let _ = log::set_boxed_logger(Box::new(Logger { level }));
    log::set_max_level(level);
}

pub fn lines() -> Vec<(log::Level, String)> {
    LINES.lock().unwrap().iter().cloned().collect()
}
