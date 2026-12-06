//! Canon EOS device properties: codes, wire types and human-readable labels.
//!
//! Value tables come from public reverse-engineering work (libgphoto2,
//! LGPL; only the numeric facts are reused here).

/// How a property's value is laid out on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WireType {
    U8,
    I8,
    U16,
    U32,
    I32,
    Str,
    /// The special image quality structure (JPEG/RAW size and compression).
    ImageFormat,
    /// Anything else: kept as raw bytes.
    Opaque,
}

pub type Labels = &'static [(u32, &'static str)];

#[derive(Debug, Clone, Copy)]
pub struct PropDef {
    pub code: u16,
    /// Stable API name, e.g. "iso".
    pub key: &'static str,
    /// Display name, e.g. "ISO".
    pub name: &'static str,
    pub wire: WireType,
    pub labels: Option<Labels>,
    pub writable: bool,
    /// Group in user interfaces.
    pub group: Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Exposure,
    Image,
    Focus,
    Camera,
    Info,
}

pub mod code {
    pub const APERTURE: u16 = 0xD101;
    pub const SHUTTER_SPEED: u16 = 0xD102;
    pub const ISO: u16 = 0xD103;
    pub const EXP_COMPENSATION: u16 = 0xD104;
    pub const AE_MODE: u16 = 0xD105;
    pub const DRIVE_MODE: u16 = 0xD106;
    pub const METERING: u16 = 0xD107;
    pub const FOCUS_MODE: u16 = 0xD108;
    pub const WHITE_BALANCE: u16 = 0xD109;
    pub const COLOR_TEMPERATURE: u16 = 0xD10A;
    pub const WB_ADJUST_A: u16 = 0xD10B;
    pub const WB_ADJUST_B: u16 = 0xD10C;
    pub const COLOR_SPACE: u16 = 0xD10F;
    pub const PICTURE_STYLE: u16 = 0xD110;
    pub const BATTERY: u16 = 0xD111;
    pub const AUTO_POWER_OFF: u16 = 0xD114;
    pub const OWNER: u16 = 0xD115;
    pub const MODEL_ID: u16 = 0xD116;
    pub const AVAILABLE_SHOTS: u16 = 0xD11B;
    pub const CAPTURE_DESTINATION: u16 = 0xD11C;
    pub const IMAGE_FORMAT: u16 = 0xD120;
    pub const IMAGE_FORMAT_CF: u16 = 0xD121;
    pub const IMAGE_FORMAT_SD: u16 = 0xD122;
    pub const IMAGE_FORMAT_EXT_HD: u16 = 0xD123;
    pub const AE_MODE_DIAL: u16 = 0xD138;
    pub const HIGHLIGHT_TONE: u16 = 0xD13B;
    pub const HIGH_ISO_NR: u16 = 0xD178;
    pub const MULTI_ASPECT: u16 = 0xD194;
    pub const SERIAL_NUMBER: u16 = 0xD1AF;
    pub const EVF_OUTPUT_DEVICE: u16 = 0xD1B0;
    pub const EVF_MODE: u16 = 0xD1B1;
    pub const LV_AF_SYSTEM: u16 = 0xD1BA;
    pub const ALO: u16 = 0xD1C1;
    pub const ARTIST: u16 = 0xD1D0;
    pub const COPYRIGHT: u16 = 0xD1D1;
    pub const FOCUS_INFO_EX: u16 = 0xD1D3;
    pub const LENS_NAME: u16 = 0xD1D8;
    pub const AEB: u16 = 0xD1D9;
    pub const SHUTTER_COUNTER: u16 = 0xD1AC;
    pub const CAMERA_TIME: u16 = 0xD113;
    pub const QUICK_REVIEW: u16 = 0xD1A9;
    pub const LCD_BRIGHTNESS: u16 = 0xD1DE;
    pub const NICKNAME: u16 = 0xD125;
}

/// Capture destination values.
pub const DEST_CARD: u32 = 2;
pub const DEST_PC: u32 = 4;

use Group::*;
use WireType::*;

pub static DEFS: &[PropDef] = &[
    // exposure
    def(
        code::AE_MODE,
        "mode",
        "Shooting mode",
        U16,
        Some(AE_MODES),
        false,
        Exposure,
    ),
    def(code::ISO, "iso", "ISO", U16, Some(ISO), true, Exposure),
    def(
        code::SHUTTER_SPEED,
        "shutter",
        "Shutter speed",
        U16,
        Some(SHUTTER),
        true,
        Exposure,
    ),
    def(
        code::APERTURE,
        "aperture",
        "Aperture",
        U16,
        Some(APERTURE),
        true,
        Exposure,
    ),
    def(
        code::EXP_COMPENSATION,
        "ev",
        "Exposure compensation",
        U8,
        Some(EXP_COMP),
        true,
        Exposure,
    ),
    def(
        code::METERING,
        "metering",
        "Metering",
        U8,
        Some(METERING),
        true,
        Exposure,
    ),
    def(
        code::AEB,
        "aeb",
        "Exposure bracketing",
        U16,
        Some(AEB),
        true,
        Exposure,
    ),
    def(
        code::ALO,
        "alo",
        "Auto Lighting Optimizer",
        U32,
        Some(ALO),
        true,
        Exposure,
    ),
    def(
        code::HIGHLIGHT_TONE,
        "highlighttone",
        "Highlight tone priority",
        U32,
        None,
        true,
        Exposure,
    ),
    // image
    def(
        code::IMAGE_FORMAT,
        "quality",
        "Image quality",
        ImageFormat,
        None,
        true,
        Image,
    ),
    def(
        code::WHITE_BALANCE,
        "whitebalance",
        "White balance",
        U8,
        Some(WB),
        true,
        Image,
    ),
    def(
        code::COLOR_TEMPERATURE,
        "colortemp",
        "Color temperature (K)",
        U32,
        None,
        true,
        Image,
    ),
    def(
        code::WB_ADJUST_A,
        "wbshift_ab",
        "WB shift blue/amber",
        I32,
        None,
        true,
        Image,
    ),
    def(
        code::WB_ADJUST_B,
        "wbshift_gm",
        "WB shift green/magenta",
        I32,
        None,
        true,
        Image,
    ),
    def(
        code::PICTURE_STYLE,
        "picturestyle",
        "Picture style",
        U8,
        Some(PICTURE_STYLE),
        true,
        Image,
    ),
    def(
        code::COLOR_SPACE,
        "colorspace",
        "Color space",
        U16,
        Some(COLOR_SPACE),
        true,
        Image,
    ),
    def(
        code::MULTI_ASPECT,
        "aspect",
        "Aspect ratio",
        U32,
        Some(ASPECT),
        true,
        Image,
    ),
    def(
        code::HIGH_ISO_NR,
        "highisonr",
        "High ISO noise reduction",
        U16,
        Some(HIGH_ISO_NR),
        true,
        Image,
    ),
    // focus / drive
    def(
        code::FOCUS_MODE,
        "focusmode",
        "Focus mode",
        U32,
        Some(FOCUS_MODES),
        true,
        Focus,
    ),
    def(
        code::LV_AF_SYSTEM,
        "afmethod",
        "AF method",
        U32,
        Some(AF_METHODS),
        true,
        Focus,
    ),
    def(
        code::DRIVE_MODE,
        "drive",
        "Drive mode",
        U16,
        Some(DRIVE),
        true,
        Focus,
    ),
    // camera
    def(
        code::CAPTURE_DESTINATION,
        "capturetarget",
        "Save photos to",
        U32,
        Some(DESTINATIONS),
        true,
        Camera,
    ),
    def(
        code::AUTO_POWER_OFF,
        "autopoweroff",
        "Auto power off",
        I32,
        None,
        true,
        Camera,
    ),
    def(
        code::QUICK_REVIEW,
        "review",
        "Image review time",
        U16,
        None,
        true,
        Camera,
    ),
    def(code::OWNER, "owner", "Owner", Str, None, true, Camera),
    def(code::ARTIST, "artist", "Artist", Str, None, true, Camera),
    def(
        code::COPYRIGHT,
        "copyright",
        "Copyright",
        Str,
        None,
        true,
        Camera,
    ),
    def(
        code::EVF_OUTPUT_DEVICE,
        "evfoutput",
        "Live view output",
        U32,
        Some(EVF_OUTPUT),
        true,
        Camera,
    ),
    def(
        code::EVF_MODE,
        "evfmode",
        "Live view",
        U16,
        Some(OFF_ON),
        true,
        Camera,
    ),
    // info (read only)
    def(
        code::BATTERY,
        "battery",
        "Battery",
        U16,
        Some(BATTERY),
        false,
        Info,
    ),
    def(
        code::AVAILABLE_SHOTS,
        "shotsleft",
        "Shots left",
        U32,
        None,
        false,
        Info,
    ),
    def(code::LENS_NAME, "lens", "Lens", Str, None, false, Info),
    def(
        code::SERIAL_NUMBER,
        "serial",
        "Serial number",
        Str,
        None,
        false,
        Info,
    ),
    def(
        code::SHUTTER_COUNTER,
        "shuttercount",
        "Shutter count",
        U32,
        None,
        false,
        Info,
    ),
    def(
        code::AE_MODE_DIAL,
        "modedial",
        "Mode dial",
        U16,
        Some(AE_MODES),
        false,
        Info,
    ),
    def(
        code::FOCUS_INFO_EX,
        "focusinfo",
        "Focus info",
        Opaque,
        None,
        false,
        Info,
    ),
];

const fn def(
    code: u16,
    key: &'static str,
    name: &'static str,
    wire: WireType,
    labels: Option<Labels>,
    writable: bool,
    group: Group,
) -> PropDef {
    PropDef {
        code,
        key,
        name,
        wire,
        labels,
        writable,
        group,
    }
}

pub fn by_code(code: u16) -> Option<&'static PropDef> {
    DEFS.iter().find(|d| d.code == code)
}

pub fn by_key(key: &str) -> Option<&'static PropDef> {
    let k = key.trim().to_ascii_lowercase();
    // aliases used by digiCamControl and other tools
    let k = match k.as_str() {
        "camera.isonumber" | "isonumber" | "camera.iso" => "iso",
        "camera.shutterspeed" | "shutterspeed" | "tv" => "shutter",
        "camera.fnumber" | "fnumber" | "camera.aperture" | "f" | "av" => "aperture",
        "camera.whitebalance" | "wb" | "camera.wb" => "whitebalance",
        "camera.exposurecompensation" | "exposurecompensation" | "expcomp" => "ev",
        "camera.mode" | "aemode" | "exposuremode" => "mode",
        "camera.compressionsetting" | "imagequality" | "imageformat" => "quality",
        "camera.focusmode" => "focusmode",
        "camera.drivemode" | "drivemode" => "drive",
        "camera.meteringmode" | "meteringmode" => "metering",
        other => other,
    };
    if let Some(hex) = k.strip_prefix("0x").or_else(|| k.strip_prefix("prop_")) {
        if let Ok(c) = u16::from_str_radix(hex, 16) {
            return by_code(c);
        }
    }
    DEFS.iter().find(|d| d.key == k)
}

/// Wire type for properties without a definition (best guess, like libgphoto2).
pub fn wire_for(code: u16) -> WireType {
    if let Some(d) = by_code(code) {
        return d.wire;
    }
    match code {
        0xD121..=0xD123 => ImageFormat,
        _ => U32,
    }
}

pub fn label(labels: Labels, v: u32) -> Option<&'static str> {
    labels.iter().find(|(x, _)| *x == v).map(|(_, l)| *l)
}

// ---------- value tables ----------

pub static OFF_ON: Labels = &[(0, "Off"), (1, "On")];

pub static AE_MODES: Labels = &[
    (0x00, "P"),
    (0x01, "Tv"),
    (0x02, "Av"),
    (0x03, "M"),
    (0x04, "Bulb"),
    (0x05, "A-DEP"),
    (0x06, "DEP"),
    (0x07, "Custom"),
    (0x08, "Lock"),
    (0x09, "Scene Intelligent Auto"),
    (0x0a, "Night Portrait"),
    (0x0b, "Sports"),
    (0x0c, "Portrait"),
    (0x0d, "Landscape"),
    (0x0e, "Close-up"),
    (0x0f, "Flash Off"),
    (0x10, "C2"),
    (0x11, "C3"),
    (0x13, "Creative Auto"),
    (0x14, "Movie"),
    (0x16, "Auto"),
    (0x17, "Handheld Night Scene"),
    (0x18, "HDR Backlight Control"),
    (0x19, "SCN"),
    (0x1b, "Food"),
    (0x1e, "Grainy B/W"),
    (0x1f, "Soft focus"),
    (0x20, "Toy camera"),
    (0x21, "Fish-eye"),
    (0x22, "Water painting"),
    (0x23, "Miniature"),
    (0x2d, "Panning"),
    (0x31, "HDR"),
    (0x32, "Self Portrait"),
    (0x33, "Hybrid Auto"),
    (0x34, "Smooth skin"),
    (0x37, "Fv"),
];

pub static ISO: Labels = &[
    (0x0000, "Auto"),
    (0x0040, "50"),
    (0x0043, "64"),
    (0x0045, "80"),
    (0x0048, "100"),
    (0x004b, "125"),
    (0x004d, "160"),
    (0x0050, "200"),
    (0x0053, "250"),
    (0x0055, "320"),
    (0x0058, "400"),
    (0x005b, "500"),
    (0x005d, "640"),
    (0x0060, "800"),
    (0x0063, "1000"),
    (0x0065, "1250"),
    (0x0068, "1600"),
    (0x006b, "2000"),
    (0x006d, "2500"),
    (0x0070, "3200"),
    (0x0073, "4000"),
    (0x0075, "5000"),
    (0x0078, "6400"),
    (0x007b, "8000"),
    (0x007d, "10000"),
    (0x0080, "12800"),
    (0x0083, "16000"),
    (0x0085, "20000"),
    (0x0088, "25600"),
    (0x008b, "32000"),
    (0x008d, "40000"),
    (0x0090, "51200"),
    (0x0093, "64000"),
    (0x0095, "80000"),
    (0x0098, "102400"),
    (0x00a0, "204800"),
];

pub static SHUTTER: Labels = &[
    (0x0000, "Auto"),
    (0x000c, "Bulb"),
    (0x0010, "30\""),
    (0x0013, "25\""),
    (0x0015, "20\""),
    (0x0018, "15\""),
    (0x001b, "13\""),
    (0x001c, "10\""),
    (0x001d, "10\""),
    (0x0020, "8\""),
    (0x0023, "6\""),
    (0x0024, "6\""),
    (0x0025, "5\""),
    (0x0028, "4\""),
    (0x002b, "3.2\""),
    (0x002c, "3\""),
    (0x002d, "2.5\""),
    (0x0030, "2\""),
    (0x0033, "1.6\""),
    (0x0034, "1.5\""),
    (0x0035, "1.3\""),
    (0x0038, "1\""),
    (0x003b, "0.8\""),
    (0x003c, "0.7\""),
    (0x003d, "0.6\""),
    (0x0040, "0.5\""),
    (0x0043, "0.4\""),
    (0x0044, "0.3\""),
    (0x0045, "0.3\""),
    (0x0048, "1/4"),
    (0x004b, "1/5"),
    (0x004c, "1/6"),
    (0x004d, "1/6"),
    (0x0050, "1/8"),
    (0x0053, "1/10"),
    (0x0054, "1/10"),
    (0x0055, "1/13"),
    (0x0058, "1/15"),
    (0x005b, "1/20"),
    (0x005c, "1/20"),
    (0x005d, "1/25"),
    (0x0060, "1/30"),
    (0x0063, "1/40"),
    (0x0064, "1/45"),
    (0x0065, "1/50"),
    (0x0068, "1/60"),
    (0x006b, "1/80"),
    (0x006c, "1/90"),
    (0x006d, "1/100"),
    (0x0070, "1/125"),
    (0x0073, "1/160"),
    (0x0074, "1/180"),
    (0x0075, "1/200"),
    (0x0078, "1/250"),
    (0x007b, "1/320"),
    (0x007c, "1/350"),
    (0x007d, "1/400"),
    (0x0080, "1/500"),
    (0x0083, "1/640"),
    (0x0084, "1/750"),
    (0x0085, "1/800"),
    (0x0088, "1/1000"),
    (0x008b, "1/1250"),
    (0x008c, "1/1500"),
    (0x008d, "1/1600"),
    (0x0090, "1/2000"),
    (0x0093, "1/2500"),
    (0x0094, "1/3000"),
    (0x0095, "1/3200"),
    (0x0098, "1/4000"),
    (0x009b, "1/5000"),
    (0x009c, "1/6000"),
    (0x009d, "1/6400"),
    (0x00a0, "1/8000"),
    (0x00a8, "1/16000"),
];

pub static APERTURE: Labels = &[
    (0x0000, "Auto"),
    (0x0008, "1.0"),
    (0x000b, "1.1"),
    (0x000c, "1.2"),
    (0x000d, "1.2"),
    (0x0010, "1.4"),
    (0x0013, "1.6"),
    (0x0014, "1.8"),
    (0x0015, "1.8"),
    (0x0018, "2.0"),
    (0x001b, "2.2"),
    (0x001c, "2.5"),
    (0x001d, "2.5"),
    (0x0020, "2.8"),
    (0x0023, "3.2"),
    (0x0024, "3.5"),
    (0x0025, "3.5"),
    (0x0028, "4.0"),
    (0x002b, "4.5"),
    (0x002c, "4.5"),
    (0x002d, "5.0"),
    (0x0030, "5.6"),
    (0x0033, "6.3"),
    (0x0034, "6.7"),
    (0x0035, "7.1"),
    (0x0038, "8.0"),
    (0x003b, "9.0"),
    (0x003c, "9.5"),
    (0x003d, "10"),
    (0x0040, "11"),
    (0x0043, "13"),
    (0x0044, "13"),
    (0x0045, "14"),
    (0x0048, "16"),
    (0x004b, "18"),
    (0x004c, "19"),
    (0x004d, "20"),
    (0x0050, "22"),
    (0x0053, "25"),
    (0x0054, "27"),
    (0x0055, "29"),
    (0x0058, "32"),
    (0x005b, "36"),
    (0x005c, "38"),
    (0x005d, "40"),
    (0x0060, "45"),
];

pub static EXP_COMP: Labels = &[
    (0x28, "+5"),
    (0x25, "+4 2/3"),
    (0x24, "+4 1/2"),
    (0x23, "+4 1/3"),
    (0x20, "+4"),
    (0x1d, "+3 2/3"),
    (0x1c, "+3 1/2"),
    (0x1b, "+3 1/3"),
    (0x18, "+3"),
    (0x15, "+2 2/3"),
    (0x14, "+2 1/2"),
    (0x13, "+2 1/3"),
    (0x10, "+2"),
    (0x0d, "+1 2/3"),
    (0x0c, "+1 1/2"),
    (0x0b, "+1 1/3"),
    (0x08, "+1"),
    (0x05, "+2/3"),
    (0x04, "+1/2"),
    (0x03, "+1/3"),
    (0x00, "0"),
    (0xfd, "-1/3"),
    (0xfc, "-1/2"),
    (0xfb, "-2/3"),
    (0xf8, "-1"),
    (0xf5, "-1 1/3"),
    (0xf4, "-1 1/2"),
    (0xf3, "-1 2/3"),
    (0xf0, "-2"),
    (0xed, "-2 1/3"),
    (0xec, "-2 1/2"),
    (0xeb, "-2 2/3"),
    (0xe8, "-3"),
    (0xe5, "-3 1/3"),
    (0xe4, "-3 1/2"),
    (0xe3, "-3 2/3"),
    (0xe0, "-4"),
    (0xdd, "-4 1/3"),
    (0xdc, "-4 1/2"),
    (0xdb, "-4 2/3"),
    (0xd8, "-5"),
];

pub static METERING: Labels = &[
    (1, "Spot"),
    (3, "Evaluative"),
    (4, "Partial"),
    (5, "Center-weighted average"),
    (0, "Center-weighted"),
    (2, "Average"),
    (6, "Spot (AF point)"),
    (7, "Multi spot"),
];

pub static WB: Labels = &[
    (0, "Auto"),
    (23, "Auto (white priority)"),
    (1, "Daylight"),
    (8, "Shade"),
    (2, "Cloudy"),
    (3, "Tungsten"),
    (4, "White fluorescent"),
    (5, "Flash"),
    (6, "Custom"),
    (9, "Color temperature"),
    (10, "PC-1"),
    (11, "PC-2"),
    (12, "PC-3"),
    (20, "PC-4"),
    (21, "PC-5"),
    (15, "Custom 2"),
    (16, "Custom 3"),
    (18, "Custom 4"),
    (19, "Custom 5"),
];

pub static PICTURE_STYLE: Labels = &[
    (0x87, "Auto"),
    (0x81, "Standard"),
    (0x82, "Portrait"),
    (0x83, "Landscape"),
    (0x88, "Fine detail"),
    (0x84, "Neutral"),
    (0x85, "Faithful"),
    (0x86, "Monochrome"),
    (0x21, "User 1"),
    (0x22, "User 2"),
    (0x23, "User 3"),
];

pub static COLOR_SPACE: Labels = &[(1, "sRGB"), (2, "Adobe RGB")];
pub static ASPECT: Labels = &[
    (0, "3:2"),
    (2, "4:3"),
    (7, "16:9"),
    (1, "1:1"),
    (0xd, "1.6x crop"),
];
pub static HIGH_ISO_NR: Labels = &[
    (0, "Off"),
    (1, "Low"),
    (2, "Standard"),
    (3, "High"),
    (4, "Multi Shot"),
];
pub static FOCUS_MODES: Labels = &[
    (0, "One Shot"),
    (1, "AI Servo"),
    (2, "AI Focus"),
    (3, "Manual"),
];
pub static AF_METHODS: Labels = &[
    (0, "Quick"),
    (1, "Spot / 1-point"),
    (2, "Face + Tracking"),
    (3, "Multi"),
    (4, "Zone"),
    (5, "Expand AF area +"),
    (6, "Expand AF area around"),
    (7, "Large zone H"),
    (8, "Large zone V"),
    (9, "Catch AF"),
    (10, "Spot AF"),
    (11, "Flexible zone 1"),
    (12, "Flexible zone 2"),
    (13, "Flexible zone 3"),
    (14, "Whole area"),
];
pub static DRIVE: Labels = &[
    (0x00, "Single"),
    (0x01, "Continuous"),
    (0x04, "Continuous high"),
    (0x05, "Continuous low"),
    (0x10, "Self-timer 10s"),
    (0x11, "Self-timer 2s"),
    (0x07, "Self-timer continuous"),
    (0x13, "Single silent"),
    (0x14, "Continuous silent"),
    (0x06, "Silent single"),
    (0x12, "Super high speed"),
    (0x15, "Silent HS continuous"),
    (0x16, "Silent LS continuous"),
];
pub static AEB: Labels = &[
    (0x00, "Off"),
    (0x03, "±1/3"),
    (0x05, "±2/3"),
    (0x08, "±1"),
    (0x0b, "±1 1/3"),
    (0x0d, "±1 2/3"),
    (0x10, "±2"),
    (0x13, "±2 1/3"),
    (0x15, "±2 2/3"),
    (0x18, "±3"),
];
pub static ALO: Labels = &[
    (0x10000, "Standard"),
    (0x10101, "Low"),
    (0x10202, "High"),
    (0x10303, "Off"),
    (0x00000, "Standard (off in M)"),
    (0x00101, "Low (off in M)"),
    (0x00202, "High (off in M)"),
    (0x00303, "Off (off in M)"),
    (1, "x1"),
    (2, "x2"),
    (3, "x3"),
];
pub static BATTERY: Labels = &[
    (2, "100%"),
    (4, "75%"),
    (1, "50%"),
    (5, "25%"),
    (0, "Low"),
    (3, "AC power"),
];
pub static DESTINATIONS: Labels = &[
    (DEST_PC, "Computer"),
    (DEST_CARD, "Memory card"),
    (1, "Memory card"),
    (6, "Computer + card"),
];
pub static EVF_OUTPUT: Labels = &[
    (0, "Off"),
    (1, "Camera screen"),
    (2, "Computer"),
    (3, "Camera + computer"),
];

// ---------- image quality ----------

/// One file of an image-quality setting (a RAW+JPEG setting has two).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct QualityPart {
    /// 1 = JPEG, 6 = RAW.
    pub kind: u32,
    /// 0 L, 1 M, 2 S, 0xe S1, 0xf S2, 0x10 S3, 5 M1, 6 M2.
    pub size: u32,
    /// 2 normal, 3 fine (or C-RAW), 4 lossless RAW.
    pub compression: u32,
}

pub type Quality = Vec<QualityPart>;

pub fn parse_quality(b: &[u8]) -> Option<(Quality, usize)> {
    use crate::ptp::u32_at;
    let n = u32_at(b, 0) as usize;
    if !(1..=2).contains(&n) || b.len() < 4 + n * 16 {
        return None;
    }
    let mut q = Vec::new();
    let mut o = 4;
    for _ in 0..n {
        let len = u32_at(b, o) as usize;
        if len < 16 {
            return None;
        }
        q.push(QualityPart {
            kind: u32_at(b, o + 4),
            size: u32_at(b, o + 8),
            compression: u32_at(b, o + 12),
        });
        o += len;
    }
    Some((q, o))
}

pub fn encode_quality(q: &[QualityPart]) -> Vec<u8> {
    let mut o = Vec::new();
    o.extend_from_slice(&(q.len() as u32).to_le_bytes());
    for p in q {
        for v in [16u32, p.kind, p.size, p.compression] {
            o.extend_from_slice(&v.to_le_bytes());
        }
    }
    o
}

pub fn quality_label(q: &[QualityPart]) -> String {
    let part = |p: &QualityPart| -> String {
        if p.kind == 6 {
            let base = match p.size {
                1 => "M-RAW",
                2 => "S-RAW",
                _ => "RAW",
            };
            if p.compression == 3 {
                "C-RAW".into()
            } else {
                base.into()
            }
        } else {
            let size = match p.size {
                0 => "L",
                1 => "M",
                2 => "S",
                5 => "M1",
                6 => "M2",
                0xe => "S1",
                0xf => "S2",
                0x10 => "S3",
                _ => "?",
            };
            let comp = match p.compression {
                3 => " Fine",
                2 => " Normal",
                _ => "",
            };
            match p.kind {
                1 => format!("{size}{comp} JPEG"),
                // HEIF (R50 with HDR PQ on) and anything else: the type's wire value is not
                // confirmed, so it is shown as a number
                k => format!("{size}{comp} (type {k})"),
            }
        }
    };
    let mut parts: Vec<&QualityPart> = q.iter().collect();
    parts.sort_by_key(|p| if p.kind == 6 { 0 } else { 1 });
    parts.into_iter().map(part).collect::<Vec<_>>().join(" + ")
}

/// Rank used to pick "best" quality automatically: largest Fine JPEG wins.
pub fn jpeg_rank(q: &[QualityPart]) -> i32 {
    let Some(j) = q.iter().find(|p| p.kind == 1) else {
        return -1000;
    };
    let size_score = match j.size {
        0 => 100,
        5 => 80,
        1 => 70,
        6 => 60,
        2 => 40,
        0xe => 30,
        0xf => 20,
        _ => 10,
    };
    let comp_score = if j.compression == 3 { 5 } else { 0 };
    // JPEG only beats RAW+JPEG for unattended use: smaller transfers, same JPEG.
    let raw_penalty = if q.iter().any(|p| p.kind == 6) { 3 } else { 0 };
    size_score + comp_score - raw_penalty
}

// ---------- photo size ----------

/// Which JPEG the camera should make; set on every connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PhotoSize {
    /// S1 JPEG, one file (about 3000 px wide on the R100: 2976 x 1984). Plenty for prints, much
    /// faster to transfer and decode. Bodies without S1 get the nearest size (S, M2, M, M1).
    #[default]
    Small,
    /// The largest Fine JPEG (L Fine, 6000 x 4000 on the R100). A RAW+L Fine set on the camera is
    /// kept.
    Large,
    /// Leave the camera's own setting alone.
    Camera,
}

impl PhotoSize {
    /// Read a size as apps say it: `small`/`s1`/`auto`, `large`/`full`/`l`, `camera`/`keep`, or a
    /// long side in pixels (up to 3000 = small, more = large).
    pub fn parse(s: &str) -> Option<PhotoSize> {
        let s = s.trim().to_ascii_lowercase();
        Some(match s.as_str() {
            "" | "small" | "s1" | "auto" | "default" => PhotoSize::Small,
            "large" | "full" | "l" | "best" | "max" => PhotoSize::Large,
            "camera" | "keep" | "off" | "none" => PhotoSize::Camera,
            n => match n.trim_end_matches("px").parse::<f64>() {
                Ok(v) if v > 0.0 && v <= 3000.0 => PhotoSize::Small,
                Ok(v) if v > 3000.0 => PhotoSize::Large,
                _ => return None,
            },
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PhotoSize::Small => "small",
            PhotoSize::Large => "large",
            PhotoSize::Camera => "camera",
        }
    }
}

impl serde::Serialize for PhotoSize {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for PhotoSize {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = PhotoSize;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("small, large, camera or a long side in pixels")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<PhotoSize, E> {
                PhotoSize::parse(v).ok_or_else(|| E::custom(format!("unknown photo size {v:?}")))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<PhotoSize, E> {
                self.visit_str(&v.to_string())
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<PhotoSize, E> {
                self.visit_str(&v.to_string())
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<PhotoSize, E> {
                self.visit_str(&v.to_string())
            }
        }
        d.deserialize_any(V)
    }
}

/// The quality to switch to for `size`, or None if the current one is already right (or nothing
/// fitting is offered).
pub fn pick_quality(
    offered: &[Quality],
    current: &[QualityPart],
    size: PhotoSize,
) -> Option<Quality> {
    pick_quality_for(offered, current, size, None)
}

/// [`pick_quality`] for a body whose JPEG sizes are known: `small_order` lists the size codes to
/// try for [`PhotoSize::Small`], best first (see `models::Model::small_order`); after them the
/// usual order is tried.
pub fn pick_quality_for(
    offered: &[Quality],
    current: &[QualityPart],
    size: PhotoSize,
    small_order: Option<&[u32]>,
) -> Option<Quality> {
    let jpeg_only = |q: &Quality, size: u32, comp: u32| {
        q.len() == 1 && q[0].kind == 1 && q[0].size == size && q[0].compression == comp
    };
    match size {
        PhotoSize::Camera => None,
        PhotoSize::Small => {
            // S1 first; older bodies: S, M2, M, M1. Fine before Normal. One file only.
            let order: Vec<u32> = small_order
                .unwrap_or(&[])
                .iter()
                .copied()
                .chain([0xe, 2, 6, 1, 5])
                .collect();
            for sz in order {
                for comp in [3, 2] {
                    if let Some(q) = offered.iter().find(|q| jpeg_only(q, sz, comp)) {
                        return (q.as_slice() != current).then(|| q.clone());
                    }
                }
            }
            pick_quality_for(offered, current, PhotoSize::Large, None)
        }
        PhotoSize::Large => {
            let best = offered.iter().max_by_key(|q| jpeg_rank(q))?;
            let bj = *best.iter().find(|p| p.kind == 1)?;
            let same_jpeg = |q: &[QualityPart]| {
                q.iter()
                    .any(|p| p.kind == 1 && p.size == bj.size && p.compression == bj.compression)
            };
            // already the largest Fine JPEG (alone, or with a RAW the user set on the camera)
            if same_jpeg(current) {
                return None;
            }
            // RAW + a smaller JPEG: keep the RAW, make the JPEG the large one, if the camera offers it
            if let Some(r) = current.iter().find(|p| p.kind == 6) {
                if current.iter().any(|p| p.kind == 1) {
                    if let Some(q) = offered
                        .iter()
                        .find(|q| q.len() == 2 && q.contains(r) && same_jpeg(q))
                    {
                        return Some(q.clone());
                    }
                }
            }
            (jpeg_rank(best) > jpeg_rank(current)).then(|| best.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_roundtrip() {
        let q = vec![QualityPart {
            kind: 1,
            size: 0,
            compression: 3,
        }];
        let enc = encode_quality(&q);
        let (back, used) = parse_quality(&enc).unwrap();
        assert_eq!(back, q);
        assert_eq!(used, enc.len());
        assert_eq!(quality_label(&q), "L Fine JPEG");
        let rawj = vec![
            QualityPart {
                kind: 1,
                size: 0,
                compression: 3,
            },
            QualityPart {
                kind: 6,
                size: 0,
                compression: 4,
            },
        ];
        assert_eq!(quality_label(&rawj), "RAW + L Fine JPEG");
        assert!(jpeg_rank(&q) > jpeg_rank(&rawj));
    }

    fn j(size: u32, compression: u32) -> QualityPart {
        QualityPart {
            kind: 1,
            size,
            compression,
        }
    }
    const RAW: QualityPart = QualityPart {
        kind: 6,
        size: 0,
        compression: 4,
    };

    #[test]
    fn photo_size_parse() {
        assert_eq!(PhotoSize::parse("auto"), Some(PhotoSize::Small));
        assert_eq!(PhotoSize::parse(""), Some(PhotoSize::Small));
        assert_eq!(PhotoSize::parse("S1"), Some(PhotoSize::Small));
        assert_eq!(PhotoSize::parse("2400"), Some(PhotoSize::Small));
        assert_eq!(PhotoSize::parse("full"), Some(PhotoSize::Large));
        assert_eq!(PhotoSize::parse("6000"), Some(PhotoSize::Large));
        assert_eq!(PhotoSize::parse("camera"), Some(PhotoSize::Camera));
        assert_eq!(PhotoSize::parse("huge"), None);
    }

    #[test]
    fn pick() {
        // the R100's list (as the simulator reports it)
        let r100: Vec<Quality> = vec![
            vec![j(0, 3)],
            vec![j(0, 2)],
            vec![j(1, 3)],
            vec![j(1, 2)],
            vec![j(0xe, 3)],
            vec![j(0xf, 3)],
            vec![RAW],
            vec![RAW, j(0, 3)],
        ];
        use PhotoSize::*;
        // small: S1 Fine, one file, whatever was set before
        for cur in [
            vec![j(0, 3)],
            vec![RAW, j(0, 3)],
            vec![RAW],
            vec![j(1, 2)],
            vec![],
        ] {
            assert_eq!(
                pick_quality(&r100, &cur, Small),
                Some(vec![j(0xe, 3)]),
                "{cur:?}"
            );
        }
        assert_eq!(pick_quality(&r100, &[j(0xe, 3)], Small), None);
        // large: L Fine; a RAW + L Fine the user set on the camera stays
        assert_eq!(
            pick_quality(&r100, &[j(0xe, 3)], Large),
            Some(vec![j(0, 3)])
        );
        assert_eq!(pick_quality(&r100, &[j(0, 2)], Large), Some(vec![j(0, 3)]));
        assert_eq!(pick_quality(&r100, &[RAW], Large), Some(vec![j(0, 3)]));
        assert_eq!(pick_quality(&r100, &[j(0, 3)], Large), None);
        assert_eq!(pick_quality(&r100, &[RAW, j(0, 3)], Large), None);
        assert_eq!(pick_quality(&r100, &[j(0, 3), RAW], Large), None);
        // RAW + smaller JPEG: RAW kept, JPEG made large
        assert_eq!(
            pick_quality(&r100, &[RAW, j(1, 3)], Large),
            Some(vec![RAW, j(0, 3)])
        );
        // camera: never touched
        assert_eq!(pick_quality(&r100, &[RAW], Camera), None);
        // a body without S1: S, then the next size up
        let old: Vec<Quality> = vec![vec![j(0, 3)], vec![j(1, 3)], vec![j(2, 2)]];
        assert_eq!(pick_quality(&old, &[j(0, 3)], Small), Some(vec![j(2, 2)]));
        // nothing small offered: falls back to the large logic
        let l_only: Vec<Quality> = vec![vec![j(0, 3)]];
        assert_eq!(
            pick_quality(&l_only, &[j(0, 2)], Small),
            Some(vec![j(0, 3)])
        );
        // list not known: leave it
        assert_eq!(pick_quality(&[], &[j(0, 3)], Small), None);
    }

    #[test]
    fn aliases() {
        assert_eq!(by_key("camera.isonumber").unwrap().key, "iso");
        assert_eq!(by_key("0xd102").unwrap().key, "shutter");
    }
}
