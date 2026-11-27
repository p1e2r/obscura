//! Picture Transfer Protocol (ISO 15740) building blocks: operation and
//! response codes, little-endian readers/writers and the DeviceInfo dataset.

use crate::error::{Error, Result};

/// Standard and Canon EOS operation codes used by this library.
pub mod op {
    pub const GET_DEVICE_INFO: u16 = 0x1001;
    pub const OPEN_SESSION: u16 = 0x1002;
    pub const CLOSE_SESSION: u16 = 0x1003;
    pub const GET_STORAGE_IDS: u16 = 0x1004;
    pub const GET_OBJECT_INFO: u16 = 0x1008;
    pub const GET_OBJECT: u16 = 0x1009;
    pub const GET_PARTIAL_OBJECT: u16 = 0x101B;

    pub const EOS_GET_STORAGE_IDS: u16 = 0x9101;
    pub const EOS_GET_OBJECT: u16 = 0x9104;
    pub const EOS_GET_PARTIAL_OBJECT: u16 = 0x9107;
    pub const EOS_GET_DEVICE_INFO_EX: u16 = 0x9108;
    pub const EOS_REMOTE_RELEASE: u16 = 0x910F;
    pub const EOS_SET_DEVICE_PROP_VALUE_EX: u16 = 0x9110;
    pub const EOS_SET_REMOTE_MODE: u16 = 0x9114;
    pub const EOS_SET_EVENT_MODE: u16 = 0x9115;
    pub const EOS_GET_EVENT: u16 = 0x9116;
    pub const EOS_TRANSFER_COMPLETE: u16 = 0x9117;
    pub const EOS_PC_HDD_CAPACITY: u16 = 0x911A;
    pub const EOS_SET_UI_LOCK: u16 = 0x911B;
    pub const EOS_RESET_UI_LOCK: u16 = 0x911C;
    pub const EOS_KEEP_DEVICE_ON: u16 = 0x911D;
    pub const EOS_REQUEST_DEVICE_PROP_VALUE: u16 = 0x9127;
    pub const EOS_REMOTE_RELEASE_ON: u16 = 0x9128;
    pub const EOS_REMOTE_RELEASE_OFF: u16 = 0x9129;
    pub const EOS_SET_REQUEST_OLC_INFO_GROUP: u16 = 0x913D;
    pub const EOS_GET_VIEWFINDER_DATA: u16 = 0x9153;
    pub const EOS_DO_AF: u16 = 0x9154;
    pub const EOS_DRIVE_LENS: u16 = 0x9155;
    pub const EOS_ZOOM: u16 = 0x9158;
    pub const EOS_ZOOM_POSITION: u16 = 0x9159;
    pub const EOS_TOUCH_AF_POSITION: u16 = 0x915B;
    pub const EOS_AF_CANCEL: u16 = 0x9160;
    pub const EOS_GET_PARTIAL_OBJECT_64: u16 = 0x9172;
}

/// Response codes.
pub mod rc {
    pub const OK: u16 = 0x2001;
    pub const GENERAL_ERROR: u16 = 0x2002;
    pub const SESSION_NOT_OPEN: u16 = 0x2003;
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x2005;
    pub const DEVICE_BUSY: u16 = 0x2019;
    pub const SESSION_ALREADY_OPEN: u16 = 0x201E;
    pub const CANON_UNKNOWN_COMMAND: u16 = 0xA001;
    pub const CANON_OPERATION_REFUSED: u16 = 0xA005;
    pub const CANON_LENS_COVER_CLOSED: u16 = 0xA006;
    pub const CANON_LOW_BATTERY: u16 = 0xA101;
    pub const CANON_NOT_READY: u16 = 0xA102;
    pub const CANON_CANNOT_MAKE_OBJECT: u16 = 0xA104;
    pub const CANON_MEMORY_STATUS_NOT_READY: u16 = 0xA106;
}

pub fn response_name(code: u16) -> &'static str {
    match code {
        0x2001 => "OK",
        0x2002 => "General error",
        0x2003 => "Session not open",
        0x2004 => "Invalid transaction ID",
        0x2005 => "Operation not supported",
        0x2006 => "Parameter not supported",
        0x2007 => "Incomplete transfer",
        0x2008 => "Invalid storage ID",
        0x2009 => "Invalid object handle",
        0x200A => "Property not supported",
        0x200C => "Store full",
        0x200F => "Access denied",
        0x2013 => "Store not available",
        0x2019 => "Device busy",
        0x201C => "Invalid parameter",
        0x201D => "Invalid property value",
        0x201E => "Session already open",
        0x201F => "Transaction cancelled",
        0xA001 => "Unknown command",
        0xA005 => "Operation refused",
        0xA006 => "Lens cover closed",
        0xA101 => "Battery low",
        0xA102 => "Not ready",
        0xA104 => "Cannot make object",
        0xA106 => "Memory status not ready",
        _ => "Unknown response",
    }
}

/// Result of one PTP transaction.
#[derive(Debug, Clone, Default)]
pub struct Response {
    pub code: u16,
    pub params: Vec<u32>,
    /// Bytes received in the data phase (empty when there was none).
    pub data: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        self.code == rc::OK
    }
    /// Turn a non-OK response into an error.
    pub fn check(self, op: &'static str) -> Result<Response> {
        if self.ok() {
            Ok(self)
        } else if self.code == rc::DEVICE_BUSY {
            Err(Error::Busy)
        } else {
            Err(Error::Response {
                op,
                code: self.code,
            })
        }
    }
}

// ---------- little-endian helpers ----------

pub fn u16_at(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .unwrap_or(0)
}
pub fn u32_at(b: &[u8], o: usize) -> u32 {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .unwrap_or(0)
}
pub fn u64_at(b: &[u8], o: usize) -> u64 {
    b.get(o..o + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
        .unwrap_or(0)
}
/// NUL-terminated 8-bit string at offset (Canon uses plain ASCII in events).
pub fn cstr_at(b: &[u8], o: usize) -> String {
    let s = b.get(o..).unwrap_or(&[]);
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf8_lossy(&s[..end]).into_owned()
}

/// Cursor for reading PTP datasets.
pub struct Reader<'a> {
    pub buf: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }
    fn need(&self, n: usize) -> Result<()> {
        if self.pos + n > self.buf.len() {
            Err(Error::Protocol(format!(
                "dataset truncated at byte {}",
                self.pos
            )))
        } else {
            Ok(())
        }
    }
    pub fn u8(&mut self) -> Result<u8> {
        self.need(1)?;
        self.pos += 1;
        Ok(self.buf[self.pos - 1])
    }
    pub fn u16(&mut self) -> Result<u16> {
        self.need(2)?;
        self.pos += 2;
        Ok(u16_at(self.buf, self.pos - 2))
    }
    pub fn u32(&mut self) -> Result<u32> {
        self.need(4)?;
        self.pos += 4;
        Ok(u32_at(self.buf, self.pos - 4))
    }
    pub fn u16_array(&mut self) -> Result<Vec<u16>> {
        let n = self.u32()? as usize;
        if n > 65536 {
            return Err(Error::Protocol("array too long".into()));
        }
        (0..n).map(|_| self.u16()).collect()
    }
    /// PTP string: u8 character count (including the terminator), then UCS-2.
    pub fn string(&mut self) -> Result<String> {
        let n = self.u8()? as usize;
        let mut units = Vec::with_capacity(n);
        for _ in 0..n {
            units.push(self.u16()?);
        }
        while units.last() == Some(&0) {
            units.pop();
        }
        Ok(String::from_utf16_lossy(&units))
    }
}

/// Writes a PTP string (used by the simulator and by PTP/IP).
pub fn put_string(out: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        out.push(0);
        return;
    }
    let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    out.push(units.len().min(255) as u8);
    for u in units.iter().take(255) {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

/// The DeviceInfo dataset (GetDeviceInfo).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct DeviceInfo {
    pub standard_version: u16,
    pub vendor_extension_id: u32,
    pub vendor_extension_version: u16,
    pub vendor_extension_desc: String,
    pub functional_mode: u16,
    pub operations: Vec<u16>,
    pub events: Vec<u16>,
    pub properties: Vec<u16>,
    pub capture_formats: Vec<u16>,
    pub image_formats: Vec<u16>,
    pub manufacturer: String,
    pub model: String,
    pub device_version: String,
    pub serial_number: String,
}

impl DeviceInfo {
    pub fn parse(data: &[u8]) -> Result<DeviceInfo> {
        let mut r = Reader::new(data);
        Ok(DeviceInfo {
            standard_version: r.u16()?,
            vendor_extension_id: r.u32()?,
            vendor_extension_version: r.u16()?,
            vendor_extension_desc: r.string()?,
            functional_mode: r.u16()?,
            operations: r.u16_array()?,
            events: r.u16_array()?,
            properties: r.u16_array()?,
            capture_formats: r.u16_array()?,
            image_formats: r.u16_array()?,
            manufacturer: r.string()?,
            model: r.string()?,
            device_version: r.string()?,
            serial_number: r.string()?,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&self.standard_version.to_le_bytes());
        o.extend_from_slice(&self.vendor_extension_id.to_le_bytes());
        o.extend_from_slice(&self.vendor_extension_version.to_le_bytes());
        put_string(&mut o, &self.vendor_extension_desc);
        o.extend_from_slice(&self.functional_mode.to_le_bytes());
        for arr in [
            &self.operations,
            &self.events,
            &self.properties,
            &self.capture_formats,
            &self.image_formats,
        ] {
            o.extend_from_slice(&(arr.len() as u32).to_le_bytes());
            for v in arr.iter() {
                o.extend_from_slice(&v.to_le_bytes());
            }
        }
        for s in [
            &self.manufacturer,
            &self.model,
            &self.device_version,
            &self.serial_number,
        ] {
            put_string(&mut o, s);
        }
        o
    }

    pub fn supports(&self, opcode: u16) -> bool {
        self.operations.contains(&opcode)
    }
}

pub const VENDOR_CANON: u32 = 0x0000_000B;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_info_roundtrip() {
        let d = DeviceInfo {
            standard_version: 100,
            vendor_extension_id: VENDOR_CANON,
            model: "Canon EOS R100".into(),
            operations: vec![0x1001, 0x9116],
            serial_number: "123".into(),
            ..Default::default()
        };
        let p = DeviceInfo::parse(&d.encode()).unwrap();
        assert_eq!(p.model, "Canon EOS R100");
        assert!(p.supports(0x9116));
        assert_eq!(p.serial_number, "123");
    }
}
