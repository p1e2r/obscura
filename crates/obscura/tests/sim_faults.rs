//! The library against a simulated R100 that misbehaves. One test function: the simulator's
//! trouble switch is global.

use obscura::transport::sim::fault::{self, Fault};
use obscura::{Camera, Error, Options};

#[test]
fn trouble() {
    // photos taken with the camera's own button pile up in its memory: they are let go, so the
    // booth's next shots still work (the R100 stops shooting once that memory is full)
    let mut cam = Camera::open_sim(Options::default()).unwrap();
    for _ in 0..6 {
        fault::press_shutter_button();
        cam.tick().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(600));
        cam.tick().unwrap();
    }
    for _ in 0..5 {
        cam.capture()
            .expect("capture after shots taken on the camera");
    }
    // the same while live view runs
    for _ in 0..6 {
        fault::press_shutter_button();
        let _ = cam.live_view_frame().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let _ = cam.live_view_frame().unwrap();
    }
    cam.capture()
        .expect("capture after shots taken on the camera in live view");

    // busy camera: a plain error, not a lost camera
    fault::set(Fault::Busy);
    let e = cam.capture().unwrap_err();
    assert!(!e.is_fatal(), "{e}");
    let e = cam.autofocus().unwrap_err();
    assert!(!e.is_fatal(), "{e}");
    fault::set(Fault::None);
    cam.capture().expect("capture after busy");

    // live view refused (menu / playback): an error the service can back off on, then live view
    // starts again by itself
    fault::set(Fault::LiveViewRefused);
    assert!(cam.live_view_frame().is_err());
    fault::set(Fault::None);
    let mut got = false;
    for _ in 0..5 {
        if cam.live_view_frame().unwrap().is_some() {
            got = true;
            break;
        }
    }
    assert!(got, "live view back after it was refused");

    // unplugged: fatal, and it can't be opened again until it's back
    fault::set(Fault::Unplugged);
    assert!(cam.capture().unwrap_err().is_fatal());
    assert!(matches!(
        Camera::open_sim(Options::default()),
        Err(Error::NotFound(_))
    ));
    fault::set(Fault::None);
    let mut cam = Camera::open_sim(Options::default()).unwrap();
    cam.capture().unwrap();
}
