//! Decoder for the Canon EOS GetEvent (0x9116) data block.
//!
//! The camera answers GetEvent with a list of records: u32 size, u32 code,
//! then code-specific data. The list ends with an 8-byte record of code 0.

use crate::canon::props::{self, WireType};
use crate::ptp::{cstr_at, u32_at};

pub mod ec {
    pub const OBJECT_ADDED_EX: u32 = 0xC181;
    pub const OBJECT_REMOVED: u32 = 0xC182;
    pub const REQUEST_OBJECT_TRANSFER: u32 = 0xC186;
    pub const PROP_VALUE_CHANGED: u32 = 0xC189;
    pub const AVAIL_LIST_CHANGED: u32 = 0xC18A;
    pub const CAMERA_STATUS_CHANGED: u32 = 0xC18B;
    pub const WILL_SOON_SHUTDOWN: u32 = 0xC18D;
    pub const OLC_INFO_CHANGED: u32 = 0xC1A5;
    pub const OBJECT_ADDED_EX64: u32 = 0xC1A7;
    pub const REQUEST_OBJECT_TRANSFER_64: u32 = 0xC1A9;
    pub const OBJECT_ADDED_EX64_LFN: u32 = 0xC1B6;
    pub const REQUEST_OBJECT_TRANSFER_64_LFN: u32 = 0xC1B8;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A property's current value. `raw` is the value bytes as sent.
    PropValue {
        code: u16,
        raw: Vec<u8>,
    },
    /// The list of values a property accepts right now.
    Allowed {
        code: u16,
        values: Vec<u32>,
        qualities: Vec<props::Quality>,
    },
    /// A new file was written to the memory card.
    ObjectAdded {
        handle: u32,
        storage: u32,
        format: u16,
        size: u64,
        name: String,
    },
    /// A photo is waiting in camera RAM for the computer to download.
    ObjectTransfer {
        handle: u32,
        format: u16,
        size: u64,
        name: String,
    },
    ObjectRemoved {
        handle: u32,
    },
    CameraStatus(u32),
    WillShutdown,
    Other {
        code: u32,
    },
}

pub fn parse(data: &[u8]) -> Vec<Event> {
    let mut out = Vec::new();
    let mut o = 0usize;
    while o + 8 <= data.len() {
        let size = u32_at(data, o) as usize;
        let code = u32_at(data, o + 4);
        if size < 8 || o + size > data.len() {
            break;
        }
        if size == 8 && code == 0 {
            break;
        }
        let r = &data[o..o + size];
        o += size;
        match code {
            ec::PROP_VALUE_CHANGED if r.len() >= 12 => {
                out.push(Event::PropValue {
                    code: u32_at(r, 8) as u16,
                    raw: r[12..].to_vec(),
                });
            }
            ec::AVAIL_LIST_CHANGED if r.len() >= 20 => {
                let prop = u32_at(r, 8) as u16;
                let kind = u32_at(r, 12);
                let count = u32_at(r, 16) as usize;
                let body = &r[20..];
                if count > 4096 {
                    continue;
                }
                if props::wire_for(prop) == WireType::ImageFormat {
                    let mut qs = Vec::new();
                    let mut p = 0;
                    for _ in 0..count {
                        match props::parse_quality(&body[p.min(body.len())..]) {
                            Some((q, used)) => {
                                qs.push(q);
                                p += used;
                            }
                            None => break,
                        }
                    }
                    out.push(Event::Allowed {
                        code: prop,
                        values: vec![],
                        qualities: qs,
                    });
                } else if kind == 3 {
                    let values = (0..count)
                        .filter(|i| 4 * i + 4 <= body.len())
                        .map(|i| u32_at(body, 4 * i))
                        .collect();
                    out.push(Event::Allowed {
                        code: prop,
                        values,
                        qualities: vec![],
                    });
                }
            }
            ec::OBJECT_ADDED_EX if r.len() > 0x28 => out.push(Event::ObjectAdded {
                handle: u32_at(r, 0x08),
                storage: u32_at(r, 0x0c),
                format: u32_at(r, 0x10) as u16,
                size: u32_at(r, 0x1c) as u64,
                name: cstr_at(r, 0x28),
            }),
            ec::OBJECT_ADDED_EX64 | ec::OBJECT_ADDED_EX64_LFN if r.len() > 0x24 => {
                out.push(Event::ObjectAdded {
                    handle: u32_at(r, 0x08),
                    storage: u32_at(r, 0x0c),
                    format: u32_at(r, 0x10) as u16,
                    size: u32_at(r, 0x1c) as u64,
                    name: if r.len() > 0x2c {
                        cstr_at(r, 0x2c)
                    } else {
                        String::new()
                    },
                })
            }
            ec::REQUEST_OBJECT_TRANSFER | ec::REQUEST_OBJECT_TRANSFER_64 if r.len() > 0x18 => out
                .push(Event::ObjectTransfer {
                    handle: u32_at(r, 0x08),
                    format: u32_at(r, 0x0c) as u16,
                    size: u32_at(r, 0x14) as u64,
                    name: if r.len() > 0x1c {
                        cstr_at(r, 0x1c)
                    } else {
                        String::new()
                    },
                }),
            ec::REQUEST_OBJECT_TRANSFER_64_LFN if r.len() >= 0x18 => {
                out.push(Event::ObjectTransfer {
                    handle: u32_at(r, 0x08),
                    format: u32_at(r, 0x0c) as u16,
                    size: u32_at(r, 0x14) as u64,
                    name: String::new(),
                })
            }
            ec::OBJECT_REMOVED if r.len() >= 12 => out.push(Event::ObjectRemoved {
                handle: u32_at(r, 8),
            }),
            ec::CAMERA_STATUS_CHANGED if r.len() >= 12 => {
                out.push(Event::CameraStatus(u32_at(r, 8)))
            }
            ec::WILL_SOON_SHUTDOWN => out.push(Event::WillShutdown),
            other => out.push(Event::Other { code: other }),
        }
    }
    out
}

/// Encoders used by the simulator (and handy for tests).
pub mod build {
    use super::ec;

    fn rec(code: u32, body: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + body.len());
        v.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
        v.extend_from_slice(&code.to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    pub fn prop_value(code: u16, value: &[u8]) -> Vec<u8> {
        let mut b = (code as u32).to_le_bytes().to_vec();
        b.extend_from_slice(value);
        rec(ec::PROP_VALUE_CHANGED, &b)
    }

    pub fn allowed(code: u16, values: &[u32]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [code as u32, 3, values.len() as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for v in values {
            b.extend_from_slice(&v.to_le_bytes());
        }
        rec(ec::AVAIL_LIST_CHANGED, &b)
    }

    pub fn allowed_raw(code: u16, count: u32, items: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        for v in [code as u32, 3, count] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(items);
        rec(ec::AVAIL_LIST_CHANGED, &b)
    }

    pub fn object_transfer(handle: u32, format: u16, size: u32, name: &str) -> Vec<u8> {
        let mut b = vec![0u8; 0x14];
        b[0..4].copy_from_slice(&handle.to_le_bytes());
        b[4..6].copy_from_slice(&format.to_le_bytes());
        b[0x0c..0x10].copy_from_slice(&size.to_le_bytes());
        b.extend_from_slice(name.as_bytes());
        b.push(0);
        rec(ec::REQUEST_OBJECT_TRANSFER, &b)
    }

    pub fn status(s: u32) -> Vec<u8> {
        rec(ec::CAMERA_STATUS_CHANGED, &s.to_le_bytes())
    }

    pub fn end() -> Vec<u8> {
        vec![8, 0, 0, 0, 0, 0, 0, 0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_records() {
        let mut d = build::prop_value(0xD103, &0x58u32.to_le_bytes());
        d.extend(build::allowed(0xD103, &[0, 0x48, 0x58]));
        d.extend(build::object_transfer(
            0x1234,
            0x3801,
            9_000_000,
            "IMG_0001.JPG",
        ));
        d.extend(build::end());
        let e = parse(&d);
        assert_eq!(e.len(), 3);
        assert_eq!(
            e[0],
            Event::PropValue {
                code: 0xD103,
                raw: 0x58u32.to_le_bytes().to_vec()
            }
        );
        assert!(matches!(&e[1], Event::Allowed { values, .. } if values == &vec![0, 0x48, 0x58]));
        assert!(
            matches!(&e[2], Event::ObjectTransfer { handle: 0x1234, size: 9_000_000, name, .. } if name == "IMG_0001.JPG")
        );
    }
}
