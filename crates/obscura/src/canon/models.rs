//! Which Canon body is on the other end, and what differs between bodies.
//!
//! Profiles exist for the bodies the photobooths use (EOS R100 and EOS R50). Any other Canon "EOS R…"
//! body gets the generic profile: the same Canon EOS PTP dialect, with nothing model-specific
//! assumed. Sources and the confidence of every fact are in `docs/models.md`.

/// How sure we are that a profile matches the real camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    /// Run against the real camera.
    Hardware,
    /// Facts from public sources (Canon spec sheets, libgphoto2's camera list); simulated only.
    Sources,
    /// No profile: an EOS R body treated like the others.
    Generic,
}

/// A JPEG size the camera offers: the image-format size code and its pixels (3:2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegSize {
    /// Size code in the image-format property: 0 L, 1 M, 0xe S1, 0xf S2.
    pub code: u32,
    pub label: &'static str,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// "Canon EOS R50": what the camera's DeviceInfo model says.
    pub name: &'static str,
    /// USB product id (vendor 0x04A9).
    pub usb_pid: Option<u16>,
    pub confidence: Confidence,
    /// JPEG sizes, largest first (empty: not known, the camera's own list decides).
    pub jpeg_sizes: &'static [JpegSize],
    /// Live view frame size the camera sends.
    pub live_view: (u32, u32),
    /// Card slots.
    pub card_slots: u8,
    /// Offers HEIF (10-bit, with HDR PQ on). While HDR PQ is on, JPEG is not offered.
    pub heif: bool,
    /// Things to know when connecting it.
    pub notes: &'static str,
}

/// Width the booth's "auto"/small photo size aims for: the smallest JPEG at least this wide.
/// (~3000 px, with some slack so a 2976 px S1 counts.)
pub const SMALL_MIN_WIDTH: u32 = 2700;

const SIZES_24MP: &[JpegSize] = &[
    JpegSize {
        code: 0,
        label: "L",
        width: 6000,
        height: 4000,
    },
    JpegSize {
        code: 1,
        label: "M",
        width: 3984,
        height: 2656,
    },
    JpegSize {
        code: 0xe,
        label: "S1",
        width: 2976,
        height: 1984,
    },
    JpegSize {
        code: 0xf,
        label: "S2",
        width: 2400,
        height: 1600,
    },
];

pub const EOS_R100: Model = Model {
    name: "Canon EOS R100",
    usb_pid: Some(0x3312),
    confidence: Confidence::Hardware,
    jpeg_sizes: SIZES_24MP,
    live_view: (960, 640),
    card_slots: 1,
    heif: false,
    notes: "",
};

pub const EOS_R50: Model = Model {
    name: "Canon EOS R50",
    usb_pid: Some(0x330D),
    confidence: Confidence::Sources,
    jpeg_sizes: SIZES_24MP,
    live_view: (960, 640),
    card_slots: 1,
    heif: true,
    notes: "turn HDR PQ shooting off (with it on the camera makes HEIF, not JPEG)",
};

/// Any other Canon EOS R body, and Canon bodies nobody knows yet.
pub const GENERIC: Model = Model {
    name: "Canon EOS (generic)",
    usb_pid: None,
    confidence: Confidence::Generic,
    jpeg_sizes: &[],
    live_view: (960, 640),
    card_slots: 1,
    heif: false,
    notes: "",
};

/// Bodies with a profile.
pub const MODELS: &[Model] = &[EOS_R100, EOS_R50];

/// Canon USB product ids known to be EOS R bodies without a profile yet (libgphoto2's camera list;
/// they get the generic profile). Names only, for listings.
pub const OTHER_USB_IDS: &[(u16, &str)] = &[(0x3320, "Canon EOS R50 V")];

/// The profile for a USB product id, if there is one.
pub fn by_usb_pid(pid: u16) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.usb_pid == Some(pid))
}

/// A name for a USB product id ("Canon EOS R50"), for listings.
pub fn usb_name(pid: u16) -> Option<&'static str> {
    by_usb_pid(pid).map(|m| m.name).or_else(|| {
        OTHER_USB_IDS
            .iter()
            .find(|(p, _)| *p == pid)
            .map(|(_, n)| *n)
    })
}

/// The part of a model string after "Canon" / "EOS", upper case: "Canon EOS R50" -> "R50",
/// "Canon EOS R50 V (simulated)" -> "R50 V".
fn short_name(model: &str) -> String {
    let m = model
        .split('(')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let m = m.strip_prefix("CANON").unwrap_or(&m).trim_start();
    let m = m.strip_prefix("EOS").unwrap_or(m).trim();
    m.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The profile for a DeviceInfo model string. Exact names only ("R50" is not "R50 V", "R10" not
/// "R100"); anything else is generic.
pub fn identify(model: &str) -> &'static Model {
    let s = short_name(model);
    MODELS
        .iter()
        .find(|m| short_name(m.name) == s)
        .unwrap_or(&GENERIC)
}

/// True for a Canon mirrorless "EOS R…" body (R, Ra, RP, R3, R5 C, R6 Mark II, R50 V, ...).
pub fn is_eos_r(model: &str) -> bool {
    let s = short_name(model);
    s.starts_with('R')
        && s[1..]
            .chars()
            .next()
            .is_none_or(|c| c.is_ascii_digit() || c == 'A' || c == 'P' || c == ' ')
}

impl Model {
    /// JPEG size codes to try for the booth's small photo, best first: the smallest JPEG at least
    /// [`SMALL_MIN_WIDTH`] wide, then larger ones. None when the sizes are not known.
    pub fn small_order(&self) -> Option<Vec<u32>> {
        if self.jpeg_sizes.is_empty() {
            return None;
        }
        let mut big: Vec<&JpegSize> = self
            .jpeg_sizes
            .iter()
            .filter(|s| s.width >= SMALL_MIN_WIDTH)
            .collect();
        big.sort_by_key(|s| s.width);
        Some(big.into_iter().map(|s| s.code).collect())
    }

    /// Pixels of a JPEG size code on this body.
    pub fn jpeg_pixels(&self, code: u32) -> Option<(u32, u32)> {
        self.jpeg_sizes
            .iter()
            .find(|s| s.code == code)
            .map(|s| (s.width, s.height))
    }

    pub fn is_generic(&self) -> bool {
        self.confidence == Confidence::Generic
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(identify("Canon EOS R50").name, "Canon EOS R50");
        assert_eq!(identify("Canon EOS R50 (simulated)").name, "Canon EOS R50");
        assert_eq!(identify("Canon EOS R100").name, "Canon EOS R100");
        assert_eq!(identify("canon eos r100").name, "Canon EOS R100");
        assert!(identify("Canon EOS R50 V").is_generic());
        assert!(identify("Canon EOS R10").is_generic());
        assert!(identify("Canon EOS R5 C").is_generic());
        assert!(identify("").is_generic());
        for r in [
            "Canon EOS R",
            "Canon EOS Ra",
            "Canon EOS RP",
            "Canon EOS R6 Mark II",
            "Canon EOS R50 V",
        ] {
            assert!(is_eos_r(r), "{r}");
        }
        assert!(!is_eos_r("Canon EOS 250D"));
        assert!(!is_eos_r("Canon EOS Rebel T7i"));
        assert!(!is_eos_r("Canon EOS M50"));
    }

    #[test]
    fn usb() {
        assert_eq!(by_usb_pid(0x330D).unwrap().name, "Canon EOS R50");
        assert_eq!(by_usb_pid(0x3312).unwrap().name, "Canon EOS R100");
        assert_eq!(usb_name(0x3320), Some("Canon EOS R50 V"));
        assert_eq!(usb_name(0x1234), None);
    }

    #[test]
    fn small() {
        // R100 and R50: S1 (2976 px), then M, then L
        assert_eq!(EOS_R100.small_order(), Some(vec![0xe, 1, 0]));
        assert_eq!(EOS_R50.small_order(), Some(vec![0xe, 1, 0]));
        assert_eq!(EOS_R50.jpeg_pixels(0xe), Some((2976, 1984)));
        assert_eq!(GENERIC.small_order(), None);
    }
}
