# Changelog

## 0.3.0

- Windows: faster camera through Windows' own camera driver, with no driver change. The transport is now `WpdPtpTransport` (`transport/wpd_ptp.rs`): Canon's PTP operations carried through the driver's MTP extension commands, with the COM calls behind a small `MtpExt` trait so the framing is unit-tested with fake drivers on every platform.
  - "wpd-ptp fast" (used when the driver lists the Canon operations it needs: SetRemoteMode, SetEventMode, GetEvent, GetViewFinderData, remote release): reads sized to the data the driver announces, or to the size the same operation had last time (no 1 MB empty buffer sent to the driver for every live view frame), read blocks up to 4 MB (back to 1 MB by itself if the driver refuses bigger), photos downloaded in 8 MB pieces (one GetPartialObject for an S1 JPEG; 1 MB pieces again if the camera refuses), and GetEvent polled every 5-25 ms instead of 20-100 ms while a photo is awaited.
  - "wpd classic": exactly the 0.2 way; used when the driver does not list those operations, or forced with `OBSCURA_WPD_PTP=0`.
  - The log says which: `camera path: wpd-ptp fast (...)` or `camera path: wpd classic (...)`. `OBSCURA_WPD_READ_KB` changes the biggest read block (64-65536 KB).
- Every capture logs its steps: `capture timing: prepare, release, wait for photo, second file, download (KB, ms, MB/s), total`.
- While live view runs, the log has its speed every 10 s: `live view: fps, ms per camera read, frame size (link)`.
- Live view frames are taken out of the camera's block without another copy.
- HTTP API unchanged.

## 0.2.0

- Windows: the camera is used only through Windows' own camera driver (WPD). The WinUSB path (nusb on Windows), the "Obscura camera driver" scheduled task, the automatic switch to WinUSB and back, `camera-driver.ps1`, `wdi-simple.exe` (libwdi) and the `usb_driver` setting are gone. Linux and macOS still use USB directly (nusb).
