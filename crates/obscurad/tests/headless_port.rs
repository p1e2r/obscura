//! A headless start whose port is taken: it waits for the port, and ends when it stays taken (it used
//! to run on for good without its API, and kept the camera).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn start(port: u16, dir: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_obscurad"))
        .args(["--headless", "--sim", "--port", &port.to_string()])
        .arg("--photos")
        .arg(dir.join("photos"))
        .arg("--config")
        .arg(dir.join("config.json"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn answers(port: u16) -> bool {
    let Ok(mut c) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
    let _ =
        c.write_all(b"GET /api/status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut s = String::new();
    let _ = c.read_to_string(&mut s);
    s.starts_with("HTTP/1.1 200")
}

#[test]
fn port_taken() {
    let dir = std::env::temp_dir().join(format!("obscura-port-{}", std::process::id()));
    // free again after 3 s: it takes it
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let mut p = start(port, &dir);
    std::thread::sleep(Duration::from_secs(3));
    drop(l);
    let t = Instant::now();
    let mut ok = false;
    while !ok && t.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(200));
        ok = answers(port);
    }
    let _ = p.kill();
    let _ = p.wait();
    assert!(ok, "the API came up once the port was free");

    // taken for good: it ends by itself, with an error code
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut p = start(l.local_addr().unwrap().port(), &dir);
    let t = Instant::now();
    let code = loop {
        if let Some(st) = p.try_wait().unwrap() {
            break st.code();
        }
        if t.elapsed() > Duration::from_secs(40) {
            let _ = p.kill();
            panic!("still running without its API");
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(code, Some(4));
    let _ = std::fs::remove_dir_all(dir);
}
