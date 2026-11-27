//! End-to-end run of the Canon protocol code against the simulated R100.

use obscura::{Camera, Options, SaveTo};

#[test]
fn full_session() {
    let mut cam = Camera::open_sim(Options::default()).unwrap();
    assert!(cam.model().contains("R100"));

    // best quality was picked automatically
    assert_eq!(cam.get("quality").unwrap().value, "L Fine JPEG");
    // photos go to the computer
    assert_eq!(cam.get("capturetarget").unwrap().value, "Computer");

    // settings by the names the photobooth / digiCamControl use
    assert_eq!(cam.set("camera.isonumber", "800").unwrap().value, "800");
    assert_eq!(cam.set("shutter", "1/200").unwrap().value, "1/200");
    assert_eq!(cam.set("aperture", "f/8").unwrap().value, "8.0");
    assert_eq!(cam.set("ev", "-0.7").unwrap().value, "-2/3");
    assert_eq!(
        cam.set("whitebalance", "daylight").unwrap().value,
        "Daylight"
    );
    assert_eq!(cam.set("colortemp", "5600").unwrap().value, "5600");
    assert_eq!(
        cam.set("quality", "RAW + L Fine JPEG").unwrap().value,
        "RAW + L Fine JPEG"
    );
    cam.set("quality", "L Fine JPEG").unwrap();
    assert!(cam.set("iso", "999999").is_err());
    assert!(cam.set("battery", "100%").is_err());
    assert!(cam.settings().len() > 20);

    // live view
    let mut frame = None;
    for _ in 0..5 {
        if let Some(f) = cam.live_view_frame().unwrap() {
            frame = Some(f);
            break;
        }
    }
    let frame = frame.expect("live view frame");
    assert_eq!(obscura::canon::camera::jpeg_size(&frame), Some((960, 640)));

    // real capture while live view runs
    for _ in 0..3 {
        let p = cam.capture().unwrap();
        assert!(p.is_jpeg());
        assert_eq!((p.width, p.height), (3000, 2000));
        assert!(p.data.len() > 50_000);
    }
    cam.close().unwrap();
}

#[test]
fn card_mode() {
    let mut cam = Camera::open_sim(Options {
        save_to: SaveTo::Card,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(cam.get("capturetarget").unwrap().value, "Memory card");
    let p = cam.capture().unwrap();
    assert!(p.name.starts_with("IMG_"));
    assert!(p.is_jpeg());
}
