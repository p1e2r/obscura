//! Windows: PTP through the built-in camera driver (Windows Portable Devices).
//!
//! Windows binds Canon cameras to its own MTP/PTP driver. Without any driver
//! swap, Canon's vendor operations go through the driver's "MTP extension"
//! commands (IPortableDevice::SendCommand), so the camera works the moment it
//! is plugged in. The driver owns the PTP session. This file is the COM side
//! ([`ComDevice`]); the framing and the fast/classic choice are in `wpd_ptp.rs`.

use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::PortableDevices::*;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VT_UI4;

use super::wpd_ptp::{self, MtpExt, ReadStart, WpdPtpTransport};
use crate::error::{Error, Result};

/// The camera through Windows' own driver (fast or classic way, see `wpd_ptp.rs`).
pub type WpdTransport = WpdPtpTransport<ComDevice>;

/// One camera opened through Windows Portable Devices.
pub struct ComDevice {
    device: IPortableDevice,
    name: String,
    /// zeroed buffer handed to READ_DATA (the driver wants one as big as the read); kept so it
    /// is not made and cleared again for every read
    zeros: Vec<u8>,
}

// The device is created in the multithreaded apartment with the free-threaded
// marshaler, so it may be used from whichever thread owns the camera.
unsafe impl Send for ComDevice {}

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
        // plugged in after Obscura started (or moved back to Windows' driver) is never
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

impl WpdPtpTransport<ComDevice> {
    /// Open the first Canon camera (or the one whose id/name contains `filter`), the fast way
    /// when the driver passes Canon's operations through and `OBSCURA_WPD_PTP` is not 0.
    pub fn open(filter: Option<&str>) -> Result<WpdTransport> {
        let mut dev = ComDevice::open(filter)?;
        let env = std::env::var("OBSCURA_WPD_PTP").ok();
        let (mode, why) = wpd_ptp::choose_mode(&mut dev, env.as_deref());
        log::info!("camera path: {} ({why})", mode.label());
        Ok(WpdPtpTransport::new(dev, mode))
    }
}

impl ComDevice {
    /// Open the first Canon camera (or the one whose id/name contains `filter`).
    pub fn open(filter: Option<&str>) -> Result<ComDevice> {
        let all = list_all()?;
        let cams: Vec<_> = all.iter().filter(|c| is_canon(c)).collect();
        // (a Windows device id spells the serial its own way: any case)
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
            Ok(ComDevice {
                device,
                name: cam.name,
                zeros: Vec::new(),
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

    /// The numbers of a collection of VT_UI4 (response parameters, vendor operation codes).
    unsafe fn u32s(c: &IPortableDevicePropVariantCollection) -> Vec<u32> {
        let mut out = Vec::new();
        let mut n = 0u32;
        // (the bindings say *const, but these are written to: pass pointers made from *mut)
        let _ = c.GetCount(std::ptr::addr_of_mut!(n) as *const u32);
        for i in 0..n {
            let mut pv = PROPVARIANT::default();
            if c.GetAt(i, std::ptr::addr_of_mut!(pv) as *const PROPVARIANT)
                .is_ok()
            {
                let a = &*pv.Anonymous.Anonymous;
                let v = match a.vt.0 {
                    // VT_UI2 / VT_I2
                    18 | 2 => a.Anonymous.uiVal as u32,
                    _ => a.Anonymous.ulVal,
                };
                out.push(v);
                let _ = PropVariantClear(&mut pv);
            }
        }
        out
    }

    unsafe fn response(&self, r: &IPortableDeviceValues) -> Result<(u16, Vec<u32>)> {
        let code = r
            .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_CODE)
            .map_err(werr)? as u16;
        let params = match r
            .GetIPortableDevicePropVariantCollectionValue(&WPD_PROPERTY_MTP_EXT_RESPONSE_PARAMS)
        {
            Ok(c) => Self::u32s(&c),
            Err(_) => Vec::new(),
        };
        Ok((code, params))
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

    unsafe fn context(r: &IPortableDeviceValues) -> Result<String> {
        let p = r
            .GetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT)
            .map_err(werr)?;
        let ctx = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(ctx)
    }

    unsafe fn with_context(&self, key: &PROPERTYKEY, ctx: &str) -> Result<IPortableDeviceValues> {
        let v = self.command(key)?;
        v.SetStringValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_CONTEXT, &HSTRING::from(ctx))
            .map_err(werr)?;
        Ok(v)
    }
}

impl MtpExt for ComDevice {
    fn vendor_opcodes(&mut self) -> Result<Vec<u16>> {
        unsafe {
            let v = self.command(&WPD_COMMAND_MTP_EXT_GET_SUPPORTED_VENDOR_OPCODES)?;
            let r = self.send(&v)?;
            let c = r
                .GetIPortableDevicePropVariantCollectionValue(
                    &WPD_PROPERTY_MTP_EXT_VENDOR_OPERATION_CODES,
                )
                .map_err(werr)?;
            Ok(Self::u32s(&c).into_iter().map(|c| c as u16).collect())
        }
    }

    fn execute(&mut self, code: u16, params: &[u32]) -> Result<(u16, Vec<u32>)> {
        unsafe {
            let v = self.start(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITHOUT_DATA_PHASE,
                code,
                params,
            )?;
            let r = self.send(&v)?;
            self.response(&r)
        }
    }

    fn execute_read(&mut self, code: u16, params: &[u32]) -> Result<ReadStart> {
        unsafe {
            let v = self.start(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_READ,
                code,
                params,
            )?;
            let r = self.send(&v)?;
            Ok(ReadStart {
                context: Self::context(&r)?,
                total: r
                    .GetUnsignedLargeIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE)
                    .unwrap_or(0),
                optimal: r
                    .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_OPTIMAL_TRANSFER_BUFFER_SIZE)
                    .unwrap_or(0),
            })
        }
    }

    fn read(&mut self, context: &str, want: u32, out: &mut Vec<u8>) -> Result<u32> {
        unsafe {
            let v = self.with_context(&WPD_COMMAND_MTP_EXT_READ_DATA, context)?;
            v.SetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_READ, want)
                .map_err(werr)?;
            if self.zeros.len() < want as usize {
                self.zeros.resize(want as usize, 0);
            }
            v.SetBufferValue(
                &WPD_PROPERTY_MTP_EXT_TRANSFER_DATA,
                &self.zeros[..want as usize],
            )
            .map_err(werr)?;
            let r = self.send(&v)?;
            let n = r
                .GetUnsignedIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_READ)
                .unwrap_or(0);
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            let mut took = 0u32;
            if r.GetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, &mut p, &mut len)
                .is_ok()
                && !p.is_null()
            {
                took = n.min(len);
                out.extend_from_slice(std::slice::from_raw_parts(p, took as usize));
                CoTaskMemFree(Some(p as *const _));
            }
            Ok(took)
        }
    }

    fn execute_write(&mut self, code: u16, params: &[u32], total: u64) -> Result<String> {
        unsafe {
            let v = self.start(
                &WPD_COMMAND_MTP_EXT_EXECUTE_COMMAND_WITH_DATA_TO_WRITE,
                code,
                params,
            )?;
            v.SetUnsignedLargeIntegerValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_TOTAL_DATA_SIZE, total)
                .map_err(werr)?;
            let r = self.send(&v)?;
            Self::context(&r)
        }
    }

    fn write(&mut self, context: &str, data: &[u8]) -> Result<()> {
        unsafe {
            let v = self.with_context(&WPD_COMMAND_MTP_EXT_WRITE_DATA, context)?;
            v.SetUnsignedIntegerValue(
                &WPD_PROPERTY_MTP_EXT_TRANSFER_NUM_BYTES_TO_WRITE,
                data.len() as u32,
            )
            .map_err(werr)?;
            v.SetBufferValue(&WPD_PROPERTY_MTP_EXT_TRANSFER_DATA, data)
                .map_err(werr)?;
            self.send(&v)?;
            Ok(())
        }
    }

    fn end(&mut self, context: &str) -> Result<(u16, Vec<u32>)> {
        unsafe {
            let v = self.with_context(&WPD_COMMAND_MTP_EXT_END_DATA_TRANSFER, context)?;
            let r = self.send(&v)?;
            self.response(&r)
        }
    }

    fn name(&self) -> String {
        self.name.clone()
    }
}

impl Drop for ComDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = self.device.Close();
        }
    }
}
