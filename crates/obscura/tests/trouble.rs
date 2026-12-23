//! A camera that has trouble in the middle of things (busy for a moment, pieces cut short, a photo
//! that arrives late): the simulated R100 behind a transport that causes it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use obscura::canon::events::build;
use obscura::ptp::{op, rc, Response};
use obscura::transport::sim::SimTransport;
use obscura::transport::{DataPhase, LinkKind, Transport};
use obscura::{Camera, Options, Result};

type Hook = Box<dyn FnMut(u16, &[u32], &mut SimTransport) -> Option<Result<Response>> + Send>;
type After = Box<dyn FnMut(u16, &[u32], &mut Response) + Send>;

/// The simulator, with a hook before each call (Some = answered here) and one on each answer.
struct Troubled {
    sim: SimTransport,
    before: Hook,
    after: After,
}

impl Transport for Troubled {
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        timeout: Duration,
    ) -> Result<Response> {
        if let Some(r) = (self.before)(code, params, &mut self.sim) {
            return r;
        }
        let mut r = self.sim.transaction(code, params, data, timeout)?;
        (self.after)(code, params, &mut r);
        Ok(r)
    }
    fn describe(&self) -> String {
        "troubled".into()
    }
    fn kind(&self) -> LinkKind {
        LinkKind::Simulator
    }
}

fn camera(before: Hook, after: After) -> Camera {
    Camera::open(
        Box::new(Troubled {
            sim: SimTransport::new(),
            before,
            after,
        }),
        Options::default(),
    )
    .unwrap()
}

fn nothing() -> Hook {
    Box::new(|_, _, _| None)
}

fn busy() -> Option<Result<Response>> {
    Some(Ok(Response {
        code: rc::DEVICE_BUSY,
        ..Default::default()
    }))
}

fn whole(p: &obscura::Photo) {
    assert!(p.data.starts_with(&[0xFF, 0xD8]), "starts like a JPEG");
    assert!(p.data.ends_with(&[0xFF, 0xD9]), "the whole photo is there");
}

/// Windows' driver (or a flaky cable) hands over less than asked: the rest is asked for again, a
/// photo that is cut off is never given out as a good one.
#[test]
fn download_cut_short_goes_on() {
    let cuts = Arc::new(AtomicU32::new(0));
    let c = cuts.clone();
    let mut cam = camera(
        nothing(),
        Box::new(move |code, _, r| {
            if code == op::GET_PARTIAL_OBJECT && c.fetch_add(1, Ordering::SeqCst) < 2 {
                let n = r.data.len() / 3;
                r.data.truncate(n);
            }
        }),
    );
    whole(&cam.capture().unwrap());
    assert!(cuts.load(Ordering::SeqCst) >= 3);
}

/// The camera says "busy" while the photo is fetched: asked again (giving up threw the photo away).
#[test]
fn download_busy_is_retried() {
    let n = AtomicU32::new(0);
    let mut cam = camera(
        Box::new(move |code, _, _| {
            (code == op::GET_PARTIAL_OBJECT && n.fetch_add(1, Ordering::SeqCst) < 3)
                .then(busy)
                .flatten()
        }),
        Box::new(|_, _, _| {}),
    );
    whole(&cam.capture().unwrap());
}

/// A photo that never comes whole is an error, not a half photo.
#[test]
fn a_photo_that_stays_cut_off_is_an_error() {
    let mut cam = camera(
        nothing(),
        Box::new(|code, p, r| {
            // nothing after the first 40 KB ever arrives
            if code == op::GET_PARTIAL_OBJECT {
                let left = 40_000usize.saturating_sub(p[1] as usize);
                r.data.truncate(left);
            }
        }),
    );
    let e = cam.capture().unwrap_err();
    assert!(!e.is_fatal(), "{e}");
}

/// Busy for a moment when the shutter is pressed (still writing the last photo): pressed again.
#[test]
fn shutter_busy_for_a_moment() {
    let n = AtomicU32::new(0);
    let mut cam = camera(
        Box::new(move |code, _, _| {
            (code == op::EOS_REMOTE_RELEASE_ON && n.fetch_add(1, Ordering::SeqCst) < 4)
                .then(busy)
                .flatten()
        }),
        Box::new(|_, _, _| {}),
    );
    whole(&cam.capture().unwrap());
}

/// Busy when asked for news right after the shot: the photo is on its way, keep waiting.
#[test]
fn events_busy_after_the_shot() {
    let shot = Arc::new(AtomicU32::new(0));
    let mut cam = camera(
        Box::new(move |code, p, _| {
            if code == op::EOS_REMOTE_RELEASE_ON && p[0] == 2 {
                shot.store(5, Ordering::SeqCst);
            }
            if code == op::EOS_GET_EVENT && shot.load(Ordering::SeqCst) > 0 {
                shot.fetch_sub(1, Ordering::SeqCst);
                return busy();
            }
            None
        }),
        Box::new(|_, _, _| {}),
    );
    whole(&cam.capture().unwrap());
}

/// The half press reports that it could not focus: the photo is taken without autofocus.
#[test]
fn focus_failed_still_shoots() {
    let mut cam = camera(
        Box::new(|code, p, _| {
            (code == op::EOS_REMOTE_RELEASE_ON && p[1] == 0).then(|| {
                Ok(Response {
                    code: rc::GENERAL_ERROR,
                    ..Default::default()
                })
            })
        }),
        Box::new(|_, _, _| {}),
    );
    whole(&cam.capture().unwrap());
}

/// The photo of the shot before arrives late, just when the next one is taken: it must not be handed
/// out as the new photo (that would be another pose, or another guest).
#[test]
fn a_late_photo_is_not_the_next_one() {
    let late = Arc::new(Mutex::new(false));
    let l = late.clone();
    let mut cam = camera(
        nothing(),
        Box::new(move |code, p, r| {
            // the half press of the next shot: with it comes the old photo's "ready"
            if code == op::EOS_REMOTE_RELEASE_ON && p[0] == 1 {
                *l.lock().unwrap() = true;
            }
            if code == op::EOS_GET_EVENT && std::mem::take(&mut *l.lock().unwrap()) {
                let mut d = build::object_transfer(0x7000_0001, 0x3801, 1000, "OLD_0001.JPG");
                d.extend_from_slice(&r.data);
                r.data = d;
            }
        }),
    );
    let p = cam.capture().unwrap();
    assert_eq!(p.name, "IMG_0001.JPG");
    whole(&p);
}

/// A live view picture that came in only half is left out (it showed as a torn picture).
#[test]
fn half_a_live_view_picture_is_left_out() {
    let n = AtomicU32::new(0);
    let mut cam = camera(
        nothing(),
        Box::new(move |code, _, r| {
            if code == op::EOS_GET_VIEWFINDER_DATA
                && r.ok()
                && n.fetch_add(1, Ordering::SeqCst) % 2 == 0
            {
                let half = r.data.len() / 2;
                r.data.truncate(half);
            }
        }),
    );
    let mut good = 0;
    for _ in 0..12 {
        if let Some(f) = cam.live_view_frame().unwrap() {
            assert!(f.ends_with(&[0xFF, 0xD9]), "a cut-off live view picture");
            good += 1;
        }
    }
    assert!(good >= 3, "{good} good pictures");
}
