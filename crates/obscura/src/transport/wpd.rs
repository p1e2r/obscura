//! Windows: PTP through the built-in camera driver (Windows Portable Devices).
//!
//! Windows binds Canon cameras to its own MTP/PTP driver. Instead of swapping
//! that driver for WinUSB, this transport sends Canon's vendor operations
//! through the driver's "MTP extension" commands, so the camera works the
//! moment it is plugged in. The driver owns the PTP session.

use std::time::Duration;

use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VT_UI4;

use super::{DataPhase, LinkKind, Transport};
use crate::error::{Error, Result};
use crate::ptp::Response;

const READ_BLOCK: u32 = 1 << 20;

pub struct WpdTransport {
    device: IPortableDevice,
    name: String,
}

// The device is created in the multithreaded apartment with the free-threaded
// marshaler, so it may be used from whichever thread owns the camera.
unsafe impl Send for WpdTransport {}

#[derive(Debug, Clone)]
pub struct WpdCameraInfo {
    pub id: String,
    pub name: String,
    pub manufacturer: String,
}

fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn werr(e: windows::core::Error) -> Error {
    let code = e.code().0 as u32;
    if code == 0x8007_048F || code == 0x8007_001F || code == 0x8002_802B {
        // device not connected / gone
        return Error::Disconnected;
    }
    Error::Usb(format!("Windows camera driver: {e}"))
}

/// Canon cameras the Windows camera driver knows about.
pub fn list() -> Result<Vec<WpdCameraInfo>> {
    Ok(list_all()?.into_iter().filter(is_canon).collect())
}

fn is_canon(c: &WpdCameraInfo) -> bool {
    c.id.to_lowercase().contains("vid_04a9")
        || c.manufacturer.to_lowercase().contains("canon")
        || c.name.to_lowercase().contains("canon")
}

/// Every device Windows Portable Devices lists right now (phones, cameras, ...).
pub fn list_all() -> Result<Vec<WpdCameraInfo>> {
    com_init();
    unsafe {
        let mgr: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER).map_err(werr)?;
        // The device list is made once per program and kept: without this, a camera that came
        // back to Windows' driver after Obscura started (from WinUSB, after a replug) is never
        // seen again until Obscura restarts.
        if let Err(e) = mgr.RefreshDeviceList() {
            log::debug!("Windows Portable Devices: RefreshDeviceList: {e}");
        }
        let mut n = 0u32;
        mgr.GetDevices(std::ptr::null_mut(), &mut n).map_err(werr)?;
        if n == 0 {
            return Ok(vec![]);
        }
        let mut ids = vec![PWSTR::null(); n as usize];
        mgr.GetDevices(ids.as_mut_ptr(), &mut n).map_err(werr)?;
        let mut out = Vec::new();
        for id in ids.into_iter().take(n as usize) {
            if id.is_null() {
                continue;
            }
            let id_s = id.to_string().unwrap_or_default();
            let pid = PCWSTR(id.0);
            let name = get_str(|b, l| mgr.GetDeviceFriendlyName(pid, b, l));
            let manufacturer = get_str(|b, l| mgr.GetDeviceManufacturer(pid, b, l));
            CoTaskMemFree(Some(id.0 as *const _));
            out.push(WpdCameraInfo {
                id: id_s,
                name,
                manufacturer,
            });
        }
        Ok(out)
    }
}

/// What Windows Portable Devices lists, when it has no Canon camera: logged when it changes and
/// every 30 s (this is asked every few seconds while no camera is found).
fn log_devices(all: &[WpdCameraInfo]) {
    use std::sync::Mutex;
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let text = if all.is_empty() {
        "none".to_owned()
    } else {
        all.iter()
            .map(|c| format!("{} [{}] {}", c.name, c.manufacturer, c.id))
            .collect::<Vec<_>>()
            .join("; ")
    };
    static AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    let mut at = AT.lock().unwrap();
    // when it changes, and at least every 30 s while it doesn't
    if last.as_deref() != Some(text.as_str())
        || at.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(30))
    {
        log::info!("Windows Portable Devices: no Canon camera; devices: {text}");
        *last = Some(text);
        *at = Some(std::time::Instant::now());
    }
}

unsafe fn get_str(f: impl Fn(PWSTR, *mut u32) -> windows::core::Result<()>) -> String {
    let mut len = 0u32;
    let _ = f(PWSTR::null(), &mut len);
    if len == 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    if f(PWSTR(buf.as_mut_ptr()), &mut len).is_err() {
        return String::new();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

impl WpdTransport {
    /// Open the first Canon camera (or the one whose id/name contains `filter`).
    pub fn open(filter: Option<&str>) -> Result<WpdTransport> {
        let all = list_all()?;
        let cams: Vec<_> = all.iter().filter(|c| is_canon(c)).collect();
        // (the serial filter is for WinUSB; a Windows device id spells it its own way: any case)
        let cam = cams
            .iter()
            .find(|c| {
                filter.is_none_or(|f| {
                    f.is_empty()
                        || c.id.to_lowercase().contains(&f.to_lowercase())
                        || c.name.contains(f)
                })
            })
            .or_else(|| cams.first())
            .map(|c| (*c).clone());
        let Some(cam) = cam else {
            log_devices(&all);
            return Err(Error::NotFound(
                "no Canon camera in Windows devices (is it switched on and plugged in?)".into(),
            ));
        };
        unsafe {
            let info: IPortableDeviceValues =
                CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                    .map_err(werr)?;
            info.SetStringValue(&WPD_CLIENT_NAME, &HSTRING::from("Obscura"))
                .map_err(werr)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)
                .map_err(werr)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)
                .map_err(werr)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)
                .map_err(werr)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_SECURITY_QUALITY_OF_SERVICE, 0x0002_0000)
                .map_err(werr)?;
            info.SetUnsignedIntegerValue(&WPD_CLIENT_DESIRED_ACCESS, 0xC000_0000)
                .map_err(werr)?;

            let device: IPortableDevice =
                CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER).map_err(werr)?;
            device.Open(&HSTRING::from(cam.id.as_str()), &info).map_err(|e| {
                Error::Usb(format!("cannot open {} through the Windows camera driver: {e} (close EOS Utility / Photos import)", cam.name))
            })?;
            log::info!("opened {} through the Windows camera driver", cam.name);
            Ok(WpdTransport {
                device,
                name: cam.name,
            })
        }
    }

    unsafe fn command(&self, key: &PROPERTYKEY) -> Result<IPortableDeviceValues> {
        let v: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER).map_err(werr)?;
        v.SetGuidValue(
            &WPD_PROPERTY_COMMON_COMMAND_CATEGORY,
            &key.fmtid as *const GUID,
        )
        .map_err(werr)?;
        v.SetUnsignedIntegerValue(&WPD_PROPERTY_COMMON_COMMAND_ID, key.pid)
            .map_err(werr)?;
        Ok(v)
    }

    unsafe fn send(&self, v: &IPortableDeviceValues) -> Result<IPortableDeviceValues> {
        let r = self.device.SendCommand(0, v).map_err(werr)?;
        if let Ok(hr) = r.GetErrorValue(&WPD_PROPERTY_COMMON_HRESULT) {
            hr.ok().map_err(werr)?;
        }
        Ok(r)
    }

    unsafe fn params(&self, params: &[u32]) -> Result<IPortableDevicePropVariantCollection> {
        let c: IPortableDevicePropVariantCollection = CoCreateInstance(
            &PortableDevicePropVariantCollection,
            None,
            CLSCTX_INPROC_SERVER,
        )
        .map_err(werr)?;
        c.ChangeType(VT_UI4.0).map_err(werr)?;
        for p in params {
            let mut pv = PROPVARIANT::default();
            (*pv.Anonymous.Anonymous).vt = VT_UI4;
            (*pv.Anonymous.Anonymous).Anonymous.ulVal = *p;
            c.Add(&pv).map_err(werr)?;
        }
        Ok(c)
    }

    unsafe fn response(&self, r: &IPortableDeviceValues, data: Vec<u8>) -> Result<Response> {
        let code = r
            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)
            .map_err(werr)? as u16;
        let mut params = Vec::new();
        if let Ok(c) =
            r.GetIPortableDevicePropVariantCollectionValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_PARAMS)
        {
            let mut n = 0u32;
            // (the bindings say *const, but these are written to: pass pointers made from *mut)
            let _ = c.GetCount(std::ptr::addr_of_mut!(n) as *const u32);
            for i in 0..n {
                let mut pv = PROPVARIANT::default();
                if c.GetAt(i, std::ptr::addr_of_mut!(pv) as *const PROPVARIANT)
                    .is_ok()
                {
                    params.push((*pv.Anonymous.Anonymous).Anonymous.ulVal);
                    let _ = PropVariantClear(&mut pv);
                }
            }
        }
        Ok(Response { code, params, data })
    }

    unsafe fn start(
        &self,
        key: &PROPERTYKEY,
        code: u16,
        params: &[u32],
    ) -> Result<IPortableDeviceValues> {
        let v = self.command(key)?;
        v.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPERATION_CODE, code as u32)
            .map_err(werr)?;
        v.SetIPortableDevicePropVariantCollectionValue(
            &WPD_PROPERTY_MTP_EXT_OPERATION_PARAMS,
            &self.params(params)?,
        )
        .map_err(werr)?;
        Ok(v)
    }

    unsafe fn end(&self, context: &str) -> Result<IPortableDeviceValues> {
        let v = self.command(&WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER)?;
        v.SetStringValue(
            &WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT,
            &HSTRING::from(context),
        )
        .map_err(werr)?;
        self.send(&v)
    }
}

impl Transport for WpdTransport {
    fn transaction(
        &mut self,
        code: u16,
        params: &[u32],
        data: DataPhase<'_>,
        _timeout: Duration,
    ) -> Result<Response> {
        unsafe {
            match data {
                DataPhase::None => {
                    let v = self.start(
                        &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITHOUT_DATA_PHASE,
                        code,
                        params,
                    )?;
                    let r = self.send(&v)?;
                    self.response(&r, Vec::new())
                }
                DataPhase::In => {
                    let v = self.start(
                        &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ,
                        code,
                        params,
                    )?;
                    let r = self.send(&v)?;
                    let ctx_p = r
                        .GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)
                        .map_err(werr)?;
                    let ctx = ctx_p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(ctx_p.0 as *const _));
                    let total = r
                        .GetUnsignedLargeIntegerValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE,
                        )
                        .unwrap_or(0);
                    let mut out = Vec::with_capacity(total.min(256 << 20) as usize);
                    let mut read_err = None;
                    while total == 0 || (out.len() as u64) < total {
                        let want = if total > 0 {
                            ((total - out.len() as u64) as u32).min(READ_BLOCK)
                        } else {
                            READ_BLOCK
                        };
                        let v = self.command(&WPD_COMMAND_MTP_EXT_READ_DATA)?;
                        v.SetStringValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT,
                            &HSTRING::from(ctx.as_str()),
                        )
                        .map_err(werr)?;
                        v.SetUnsignedIntegerValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ,
                            want,
                        )
                        .map_err(werr)?;
                        let buf = vec![0u8; want as usize];
                        v.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &buf)
                            .map_err(werr)?;
                        let r = match self.send(&v) {
                            Ok(r) => r,
                            Err(e) => {
                                read_err = Some(e);
                                break;
                            }
                        };
                        let n = r
                            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ)
                            .unwrap_or(0);
                        let mut p: *mut u8 = std::ptr::null_mut();
                        let mut len = 0u32;
                        if r.GetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &mut p, &mut len)
                            .is_ok()
                            && !p.is_null()
                        {
                            let take = n.min(len) as usize;
                            out.extend_from_slice(std::slice::from_raw_parts(p, take));
                            CoTaskMemFree(Some(p as *const _));
                        }
                        if n == 0 || n < want {
                            break;
                        }
                    }
                    let r = self.end(&ctx)?;
                    if let (Some(e), true) = (read_err, out.is_empty()) {
                        log::debug!("WPD read for 0x{code:04x}: {e}");
                    }
                    self.response(&r, out)
                }
                DataPhase::Out(bytes) => {
                    let v = self.start(
                        &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_WRITE,
                        code,
                        params,
                    )?;
                    v.SetUnsignedLargeIntegerValue(
                        &WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE,
                        bytes.len() as u64,
                    )
                    .map_err(werr)?;
                    let r = self.send(&v)?;
                    let ctx_p = r
                        .GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)
                        .map_err(werr)?;
                    let ctx = ctx_p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(ctx_p.0 as *const _));
                    for chunk in bytes.chunks(READ_BLOCK as usize) {
                        let v = self.command(&WPD_COMMAND_MTP_EXT_WRITE_DATA)?;
                        v.SetStringValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT,
                            &HSTRING::from(ctx.as_str()),
                        )
                        .map_err(werr)?;
                        v.SetUnsignedIntegerValue(
                            &WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_WRITE,
                            chunk.len() as u32,
                        )
                        .map_err(werr)?;
                        v.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, chunk)
                            .map_err(werr)?;
                        self.send(&v)?;
                    }
                    let r = self.end(&ctx)?;
                    self.response(&r, Vec::new())
                }
            }
        }
    }

    fn describe(&self) -> String {
        format!("USB {} (Windows driver)", self.name)
    }
    fn kind(&self) -> LinkKind {
        LinkKind::Usb
    }
    fn owns_session(&self) -> bool {
        true
    }
}

impl Drop for WpdTransport {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.Close();
        }
    }
}
