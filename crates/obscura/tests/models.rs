//! The booths' two bodies side by side in the simulator: EOS R100 and EOS R50 must behave the same
//! (connect, photo size, live view, capture to computer and card, events), plus the R50's HDR PQ
//! quirk.

use std::sync::Mutex;

use obscura::canon::camera::{jpeg_size, PhotoSize};
use obscura::canon::models::{self, Confidence};
use obscura::transport::sim::{fault, SimModel};
use obscura::{Camera, Options, SaveTo};

/// The simulator's shutter-button presses are global: one test at a time.
static LOCK: Mutex<()> = Mutex::new(());

const BODIES: [(SimModel, &str); 2] = [
    (SimModel::R100, "Canon EOS R100"),
    (SimModel::R50, "Canon EOS R50"),
];

fn open(m: SimModel, opts: Options) -> Camera {
    Camera::open_sim_model(m, opts).unwrap()
}

#[test]
fn detection() {
    for (m, name) in BODIES {
        let p = models::by_usb_pid(m.usb_pid()).unwrap();
        assert_eq!(p.name, name);
        let cam = open(m, Options::default());
        assert_eq!(cam.profile().name, name);
        assert!(cam.model().starts_with(name), "{}", cam.model());
    }
    assert_eq!(models::EOS_R100.confidence, Confidence::Hardware);
    assert_eq!(models::EOS_R50.confidence, Confidence::Sources);
}

#[test]
fn connect_live_view_capture() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (m, name) in BODIES {
        let mut cam = open(m, Options::default());
        // the booth's default ("auto"): S1 Fine, ~3000 px, one file; photos to the computer
        assert_eq!(cam.get("quality").unwrap().value, "S1 Fine JPEG", "{name}");
        assert_eq!(
            cam.get("capturetarget").unwrap().value,
            "Computer",
            "{name}"
        );
        assert_eq!(cam.set("iso", "400").unwrap().value, "400", "{name}");

        let frame = (0..5)
            .find_map(|_| cam.live_view_frame().unwrap())
            .expect("live view frame");
        assert_eq!(jpeg_size(&frame), Some((960, 640)), "{name}");

        for _ in 0..3 {
            let p = cam.capture().unwrap();
            assert!(p.is_jpeg(), "{name}");
            assert_eq!((p.width, p.height), (2976, 1984), "{name}");
            assert!(p.name.starts_with("IMG_") && p.name.ends_with(".JPG"));
        }
        cam.stop_live_view().unwrap();
        cam.close().unwrap();
    }
}

#[test]
fn photo_sizes() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (m, name) in BODIES {
        let mut cam = open(
            m,
            Options {
                photo_size: PhotoSize::Large,
                ..Default::default()
            },
        );
        assert_eq!(cam.get("quality").unwrap().value, "L Fine JPEG", "{name}");
        let p = cam.capture().unwrap();
        assert_eq!((p.width, p.height), (6000, 4000), "{name}");
        cam.set_photo_size(PhotoSize::Small).unwrap();
        assert_eq!(cam.get("quality").unwrap().value, "S1 Fine JPEG", "{name}");
        // what the profile says S1 is, the camera makes
        let p = cam.capture().unwrap();
        assert_eq!(
            Some((p.width, p.height)),
            cam.profile().jpeg_pixels(0xe),
            "{name}"
        );
        cam.set("quality", "M Normal JPEG").unwrap();
        cam.set_photo_size(PhotoSize::Camera).unwrap();
        assert_eq!(cam.get("quality").unwrap().value, "M Normal JPEG", "{name}");
    }
}

#[test]
fn card_and_events() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (m, name) in BODIES {
        let mut cam = open(
            m,
            Options {
                save_to: SaveTo::Card,
                ..Default::default()
            },
        );
        assert_eq!(
            cam.get("capturetarget").unwrap().value,
            "Memory card",
            "{name}"
        );
        let before = cam.shots_left().unwrap();
        let p = cam.capture().unwrap();
        assert!(p.is_jpeg() && p.name.starts_with("IMG_"), "{name}");
        cam.tick().unwrap();
        assert_eq!(cam.shots_left(), Some(before - 1), "{name}");
        cam.close().unwrap();

        // to the computer: photos from the camera's own shutter button are let go of, and the
        // next booth shot is still ours
        let mut cam = open(m, Options::default());
        for _ in 0..6 {
            fault::press_shutter_button();
            cam.tick().unwrap();
        }
        let p = cam.capture().unwrap();
        assert_eq!((p.width, p.height), (2976, 1984), "{name}");
        cam.close().unwrap();
    }
}

#[test]
fn r50_hdr_pq_still_connects() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // HDR PQ on: the R50 offers HEIF, no JPEG. Connecting must not fail, nothing is forced, and a
    // shot still comes back (as the HEIF it is).
    let mut cam = open(SimModel::R50HdrPq, Options::default());
    assert_eq!(cam.profile().name, "Canon EOS R50");
    let q = cam.get("quality").unwrap().value;
    assert!(!q.contains("JPEG"), "{q}");
    let frame = (0..5)
        .find_map(|_| cam.live_view_frame().unwrap())
        .expect("live view frame");
    assert!(jpeg_size(&frame).is_some());
    let p = cam.capture().unwrap();
    assert!(!p.is_jpeg());
    assert!(p.name.ends_with(".HIF"), "{}", p.name);
    cam.close().unwrap();
}
