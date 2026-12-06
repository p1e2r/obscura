//! Runs the whole camera API over PTP/IP against a fake Wi-Fi camera that
//! forwards to the simulator, to check the TCP framing in both directions.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use obscura::transport::sim::SimTransport;
use obscura::transport::{DataPhase, Transport};
use obscura::{Camera, Options};

fn read_pkt(s: &mut TcpStream) -> Option<(u32, Vec<u8>)> {
    let mut h = [0u8; 8];
    s.read_exact(&mut h).ok()?;
    let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
    let mut d = vec![0u8; len - 8];
    s.read_exact(&mut d).ok()?;
    Some((u32::from_le_bytes(h[4..8].try_into().unwrap()), d))
}

fn write_pkt(s: &mut TcpStream, t: u32, p: &[u8]) {
    let mut b = ((8 + p.len()) as u32).to_le_bytes().to_vec();
    b.extend_from_slice(&t.to_le_bytes());
    b.extend_from_slice(p);
    s.write_all(&b).unwrap();
}

fn fake_camera(listener: TcpListener) {
    let (mut cmd, _) = listener.accept().unwrap();
    let (t, _) = read_pkt(&mut cmd).unwrap();
    assert_eq!(t, 1, "Init_Command_Request");
    let mut ack = 7u32.to_le_bytes().to_vec();
    ack.extend_from_slice(&[0xAA; 16]);
    for u in "EOS R100".encode_utf16().chain([0]) {
        ack.extend_from_slice(&u.to_le_bytes());
    }
    write_pkt(&mut cmd, 2, &ack);
    let (mut ev, _) = listener.accept().unwrap();
    let (t, d) = read_pkt(&mut ev).unwrap();
    assert_eq!((t, u32::from_le_bytes(d[0..4].try_into().unwrap())), (3, 7));
    write_pkt(&mut ev, 4, &[]);
    std::thread::spawn(move || {
        // ping the client once to check it answers
        write_pkt(&mut ev, 13, &[]);
        let _ = read_pkt(&mut ev);
        std::thread::sleep(Duration::from_secs(30));
    });

    let mut sim = SimTransport::new();
    while let Some((t, d)) = read_pkt(&mut cmd) {
        assert_eq!(t, 6, "expected Cmd_Request");
        let phase = u32::from_le_bytes(d[0..4].try_into().unwrap());
        let code = u16::from_le_bytes(d[4..6].try_into().unwrap());
        let tid = u32::from_le_bytes(d[6..10].try_into().unwrap());
        let params: Vec<u32> = d[10..]
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        let mut out = Vec::new();
        if phase == 2 {
            let (t, _) = read_pkt(&mut cmd).unwrap();
            assert_eq!(t, 9);
            loop {
                let (t, d) = read_pkt(&mut cmd).unwrap();
                out.extend_from_slice(&d[4..]);
                if t == 12 {
                    break;
                }
            }
        }
        let dp = if phase == 2 {
            DataPhase::Out(&out)
        } else {
            DataPhase::In
        };
        let r = sim
            .transaction(code, &params, dp, Duration::from_secs(5))
            .unwrap();
        if !r.data.is_empty() {
            let mut s = tid.to_le_bytes().to_vec();
            s.extend_from_slice(&(r.data.len() as u64).to_le_bytes());
            write_pkt(&mut cmd, 9, &s);
            let chunks: Vec<&[u8]> = r.data.chunks(100_000).collect();
            for (i, c) in chunks.iter().enumerate() {
                let mut p = tid.to_le_bytes().to_vec();
                p.extend_from_slice(c);
                write_pkt(&mut cmd, if i + 1 == chunks.len() { 12 } else { 10 }, &p);
            }
        }
        let mut p = r.code.to_le_bytes().to_vec();
        p.extend_from_slice(&tid.to_le_bytes());
        for v in r.params {
            p.extend_from_slice(&v.to_le_bytes());
        }
        write_pkt(&mut cmd, 7, &p);
    }
}

#[test]
fn wifi_session() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || fake_camera(l));
    let mut cam = Camera::open_wifi(&format!("127.0.0.1:{port}"), Options::default()).unwrap();
    assert_eq!(cam.link(), obscura::LinkKind::Wifi);
    assert!(cam.link_description().contains("EOS R100"));
    assert_eq!(cam.set("iso", "1600").unwrap().value, "1600");
    let mut got = None;
    for _ in 0..5 {
        if let Some(f) = cam.live_view_frame().unwrap() {
            got = Some(f);
            break;
        }
    }
    assert!(got.is_some());
    let p = cam.capture().unwrap();
    assert_eq!((p.width, p.height), (2976, 1984));
}
