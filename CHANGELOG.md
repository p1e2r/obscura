# Changelog

## 0.2.0

- Windows: the camera is used only through Windows' own camera driver (WPD). The WinUSB path (nusb on Windows), the "Obscura camera driver" scheduled task, the automatic switch to WinUSB and back, `camera-driver.ps1`, `wdi-simple.exe` (libwdi) and the `usb_driver` setting are gone. Linux and macOS still use USB directly (nusb).
